use std::collections::BTreeMap;

use wordx_review::{
    EditOptions, FigureScope, FrontMatterSyncOptions, MergeBreakKind, MergeOptions,
    MergePackageRead, MergePackageWrite, ReviewError, SplitByKind, SplitOptions, SplitPackageWrite,
    TableScope, TocSyncOptions, XrefOptions, detect_equation_blocks_with_opts,
    detect_figure_blocks_with_opts, detect_table_blocks_with_opts, extract_front_matter,
    find_orphan_captions, merge_packages, reorder_figures_by_label, split_package,
    sync_figures_auto_with_opts, sync_front_matter_paragraphs, sync_native_xrefs, sync_toc_fields,
    sync_toc_fields_with_opts,
};
use wordx_span::{DocumentIndex, verify_well_formed_xml};

#[derive(Clone, Default)]
struct TestPkg {
    parts: BTreeMap<String, Vec<u8>>,
}

impl TestPkg {
    fn with_str(mut self, name: &str, body: &str) -> Self {
        self.parts
            .insert(name.to_string(), body.as_bytes().to_vec());
        self
    }

    fn with_bytes(mut self, name: &str, data: Vec<u8>) -> Self {
        self.parts.insert(name.to_string(), data);
        self
    }
}

impl MergePackageRead for TestPkg {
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
        String::from_utf8(bytes.clone()).map_err(|e| ReviewError::Xml(e.to_string()))
    }

    fn read_part_bytes(&self, name: &str) -> Result<Vec<u8>, ReviewError> {
        self.parts
            .get(name)
            .cloned()
            .ok_or_else(|| ReviewError::Edit(format!("missing part {name}")))
    }
}

impl MergePackageWrite for TestPkg {
    fn set_part_string(&mut self, name: &str, content: &str) {
        self.parts
            .insert(name.to_string(), content.as_bytes().to_vec());
    }

    fn set_part_bytes(&mut self, name: &str, data: Vec<u8>) {
        self.parts.insert(name.to_string(), data);
    }
}

impl SplitPackageWrite for TestPkg {
    fn remove_part(&mut self, name: &str) {
        self.parts.remove(name);
    }

    fn part_size(&self, name: &str) -> Option<u64> {
        self.parts.get(name).map(|v| v.len() as u64)
    }
}

const MIN_CT: &str = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;

#[test]
fn mre_toc_fldsimple_and_sectpr_and_containers() {
    let doc_self_closing = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr><w:fldSimple w:instr=" TOC \o &quot;1-3&quot; "/></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>1. Intro</w:t></w:r></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let (out, rep) = sync_toc_fields(doc_self_closing, None).unwrap();
    verify_well_formed_xml(&out).unwrap();
    assert_eq!(rep.entries_populated, 1);
    assert!(out.contains("1. Intro"));
    assert!(out.contains(r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>"#));
}

#[test]
fn mre_split_link_to_previous_and_footnote_comment() {
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Sec 1</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:sectPr><w:headerReference w:type="default" r:id="rId1"/><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Sec 2</w:t></w:r><w:r><w:footnoteReference w:id="1"/></w:r></w:p>"#,
        r#"<w:sectPr><w:pgSz w:w="12240" w:h="15840"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let rels = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
        r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>"#,
        r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes" Target="footnotes.xml"/>"#,
        r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="comments.xml"/>"#,
        r#"</Relationships>"#,
    );
    let hdr1 = r#"<?xml version="1.0" encoding="UTF-8"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Running Header</w:t></w:r></w:p></w:hdr>"#;
    let footnotes = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:footnote w:type="separator" w:id="-1"><w:p/></w:footnote>"#,
        r#"<w:footnote w:id="1"><w:p><w:commentRangeStart w:id="5"/><w:r><w:t>FN text</w:t></w:r><w:commentRangeEnd w:id="5"/><w:r><w:commentReference w:id="5"/></w:r></w:p></w:footnote>"#,
        r#"</w:footnotes>"#,
    );
    let comments = r#"<?xml version="1.0" encoding="UTF-8"?><w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:comment w:id="5" w:author="Rev"><w:p><w:r><w:t>Note comment</w:t></w:r></w:p></w:comment></w:comments>"#;

    let src = TestPkg::default()
        .with_str("[Content_Types].xml", MIN_CT)
        .with_str("word/document.xml", doc)
        .with_str("word/_rels/document.xml.rels", rels)
        .with_str("word/header1.xml", hdr1)
        .with_str("word/footnotes.xml", footnotes)
        .with_str("word/comments.xml", comments);

    let (_, outs) = split_package(
        &src,
        &SplitOptions {
            by: Some(SplitByKind::Section),
            ranges: None,
            prefix: "s".to_string(),
        },
        || Ok(src.clone()),
    )
    .unwrap();
    assert_eq!(outs.len(), 2);
    assert!(outs[1].package.has_part("word/header1.xml"));
    let d1 = outs[1]
        .package
        .read_part_string("word/document.xml")
        .unwrap();
    assert!(d1.contains(r#"<w:headerReference w:type="default" r:id="rId1"/>"#));
    assert_eq!(outs[1].info.comments_kept, 1);
    assert!(outs[1].package.has_part("word/comments.xml"));
}

#[test]
fn mre_merge_ref_switch_arg_vml_relid_and_parent_style() {
    let base_doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:bookmarkStart w:id="0" w:name="_Ref1"/><w:r><w:t>Base</w:t></w:r><w:bookmarkEnd w:id="0"/></w:p><w:sectPr/></w:body></w:document>"#;
    let base_styles = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="ParentStyle"><w:name w:val="Parent"/><w:rPr><w:color w:val="0000FF"/></w:rPr></w:style></w:styles>"#;

    let part_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:v="urn:schemas-microsoft-com:vml" xmlns:o="urn:schemas-microsoft-com:office:office">"#,
        r#"<w:body>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="ChildStyle"/></w:pPr><w:bookmarkStart w:id="0" w:name="_Ref1"/><w:r><w:t>Target</w:t></w:r><w:bookmarkEnd w:id="0"/></w:p>"#,
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF \* MERGEFORMAT _Ref1 \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"<w:p><w:r><w:pict><v:shape><v:imagedata o:relid="rId1"/></v:shape></w:pict></w:r></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let part_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/vml.png"/></Relationships>"#;
    let part_styles = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="ParentStyle"><w:name w:val="Parent"/><w:rPr><w:color w:val="FF0000"/></w:rPr></w:style><w:style w:type="paragraph" w:styleId="ChildStyle"><w:name w:val="Child"/><w:basedOn w:val="ParentStyle"/></w:style></w:styles>"#;

    let mut base = TestPkg::default()
        .with_str("[Content_Types].xml", MIN_CT)
        .with_str("word/document.xml", base_doc)
        .with_str("word/styles.xml", base_styles);
    let part = TestPkg::default()
        .with_str("[Content_Types].xml", MIN_CT)
        .with_str("word/document.xml", part_doc)
        .with_str("word/_rels/document.xml.rels", part_rels)
        .with_str("word/styles.xml", part_styles)
        .with_bytes("word/media/vml.png", vec![1, 2, 3]);

    let rep = merge_packages(
        &mut base,
        &[&part],
        &MergeOptions {
            break_kind: MergeBreakKind::None,
            preserve_styles: true,
        },
    )
    .unwrap();
    assert_eq!(rep.total_media_copied, 1);
    assert_eq!(rep.total_styles_remapped, 1);
    let out_doc = base.read_part_string("word/document.xml").unwrap();
    assert!(
        out_doc.contains("REF \\* MERGEFORMAT _Ref1_m1 \\h"),
        "got: {out_doc}"
    );
    assert!(out_doc.contains(r#"o:relid="rId1""#));
    let out_styles = base.read_part_string("word/styles.xml").unwrap();
    assert!(out_styles.contains(r#"w:styleId="ParentStyle_m1""#));
    assert!(out_styles.contains(r#"<w:basedOn w:val="ParentStyle_m1"/>"#));
}

#[test]
fn xref_toc_paired_fldsimple_containers_ghost_paras_stale_flags_and_switches() {
    // 1. Paired <w:fldSimple>, bare \o, \f without arg, container-wrapped TOC, bookmark-wrapped ghost paras, stale instrText flags & dirty attrs
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:ins w:id="1" w:author="Ed"><w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \f \o \h \z </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate" w:dirty="true"/></w:r><w:r><w:t>Old</w:t></w:r></w:p><w:bookmarkStart w:id="0" w:name="b1"/><w:p><w:r><w:t>Ghost</w:t></w:r></w:p><w:bookmarkEnd w:id="0"/><w:p><w:r><w:fldChar w:fldCharType="end" w:dirty="true"/></w:r></w:p></w:ins>"#,
        r#"<w:p><w:fldSimple w:instr=" TOC \a Figure \h "><w:r><w:t>Old Fig</w:t></w:r></w:fldSimple></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading4"/></w:pPr><w:r><w:t>Deep Heading</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Figure 1: Sample Caption</w:t></w:r></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let opts = TocSyncOptions {
        levels: Some("1-4".to_string()),
        ..TocSyncOptions::default()
    };
    let (out, rep) = sync_toc_fields_with_opts(doc, None, &opts).unwrap();
    verify_well_formed_xml(&out).unwrap();
    assert_eq!(rep.toc_fields_found, 2);
    assert!(
        out.contains("Deep Heading"),
        "bare \\o should cover 1-9 and opts 1-4: {out}"
    );
    assert!(
        out.contains("Figure 1: Sample Caption"),
        "\\a Figure should populate TOF: {out}"
    );
    assert!(
        !out.contains("Ghost"),
        "bookmark-wrapped ghost para must be dropped: {out}"
    );
    assert!(
        !out.contains(r#"w:dirty="true""#),
        "dirty attrs stripped: {out}"
    );
    assert!(
        out.contains(r#"\o "1-4""#),
        "stale instr flags updated: {out}"
    );
}

#[test]
fn xref_orphan_captions_protected_field_and_revision_page_breaks() {
    // 1. TOF PAGEREF should NOT hide an orphan caption in find_orphan_captions; visible prefix before field is NOT para_starts_with_protected_field
    // 2. w:pPrChange / w:moveFrom pageBreakBefore or outlineLvl must be ignored in compute_page_breaks / outlineLvl override
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \c "Figure" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF _Toc1 \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pPrChange w:id="1" w:author="A"><w:pPr><w:pageBreakBefore/><w:outlineLvl w:val="0"/></w:pPr></w:pPrChange></w:pPr><w:r><w:t>Intro</w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF _RefMissing \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Figure 2</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"<w:moveFrom w:id="2" w:author="A"><w:p><w:r><w:br w:type="page"/></w:r></w:p></w:moveFrom>"#,
        r#"<w:p><w:bookmarkStart w:id="0" w:name="_Toc1"/><w:r><w:t>Figure 1: Orphan</w:t></w:r><w:bookmarkEnd w:id="0"/></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let orphans = find_orphan_captions(doc, &idx);
    assert_eq!(
        orphans.len(),
        1,
        "TOF PAGEREF must not count as body reference: {orphans:?}"
    );

    // Sync TOC: pPrChange outlineLvl=0 must NOT be picked up as a heading, and pPrChange/moveFrom page breaks must keep H1 on page 1
    let toc_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:fldSimple w:instr=" TOC \o &quot;1-3&quot; "/></w:p>"#,
        r#"<w:p><w:pPr><w:pPrChange w:id="1" w:author="A"><w:pPr><w:pageBreakBefore/><w:outlineLvl w:val="0"/></w:pPr></w:pPrChange></w:pPr><w:r><w:t>NotAHeading</w:t></w:r></w:p>"#,
        r#"<w:moveFrom w:id="2" w:author="A"><w:p><w:r><w:br w:type="page"/></w:r></w:p></w:moveFrom>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Real Heading</w:t></w:r></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let (toc_out, toc_rep) = sync_toc_fields(toc_doc, None).unwrap();
    assert_eq!(toc_rep.entries_populated, 1);
    let toc_prefix = toc_out.split("<w:p><w:pPr><w:pPrChange").next().unwrap();
    assert!(!toc_prefix.contains("NotAHeading"));
    assert!(toc_prefix.contains("Real Heading"));
    // Verify Real Heading page number in TOC is 1 (not 2 or 3 from deleted/pPrChange page breaks)
    assert!(
        toc_prefix.contains(">1</w:t>"),
        "expected page 1 in TOC: {toc_out}"
    );
}

#[test]
fn xref_figure_table_cross_container_duplicate_label_and_sectpr() {
    // 1. Companion image/table inside textbox or across </w:sdtContent> must NOT be attached across container boundary
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
        r#"<w:sdt><w:sdtContent><w:p><w:r><w:drawing><wp:inline><wp:docPr id="1" name="P"/></wp:inline></w:drawing></w:r></w:p></w:sdtContent></w:sdt>"#,
        r#"<w:p><w:r><w:t>Figure 1: Outside SDT</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Table 1: Before Textbox</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:pict><v:shape><v:textbox><w:txbxContent><w:tbl><w:tr><w:tc><w:p><w:r><w:t>TxbxCell</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:txbxContent></v:textbox></v:shape></w:pict></w:r></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let figs =
        detect_figure_blocks_with_opts(doc, &idx, FigureScope::Main, &XrefOptions::default())
            .unwrap();
    assert_eq!(figs.len(), 1);
    assert!(
        figs[0].drawing_para.is_none(),
        "must not cross </w:sdtContent>"
    );
    let tbls = detect_table_blocks_with_opts(doc, &idx, TableScope::Main, &XrefOptions::default())
        .unwrap();
    assert_eq!(tbls.len(), 1);
    assert!(
        tbls[0].table_idx.is_none(),
        "must not pair table inside w:txbxContent"
    );

    // 2. Duplicate surviving label in reorder_figures_by_label -> explicit error
    let dup_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:t>Figure 1: First</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Figure 1: Duplicate</w:t></w:r></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let err = reorder_figures_by_label(
        dup_doc,
        FigureScope::Main,
        Some(&["1".to_string(), "1".to_string()]),
        &[],
        &EditOptions::default(),
        &XrefOptions::default(),
    );
    assert!(
        err.is_err(),
        "duplicate surviving label should fail explicitly"
    );

    // 3. Preserves <w:sectPr> on deleted figure caption paragraph
    let sect_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:t>Figure 1: Keep</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr><w:r><w:t>Figure 2: Delete Me</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Section 2</w:t></w:r></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let (reordered, _) = reorder_figures_by_label(
        sect_doc,
        FigureScope::Main,
        None,
        &["2".to_string()],
        &EditOptions::default(),
        &XrefOptions::default(),
    )
    .unwrap();
    verify_well_formed_xml(&reordered).unwrap();
    assert!(!reordered.contains("Delete Me"));
    assert!(reordered.contains(r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>"#));
}

#[test]
fn xref_seq_switches_entire_caption_ref_and_equation_guards() {
    // 1. Quoted SEQ, \h, \r, \c, case-insensitive seq, plus REF "Entire caption" replacing FIRST number
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:bookmarkStart w:id="0" w:name="_Ref1"/><w:r><w:t>Figure </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> seq "Figure" \r 2 </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>2</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t>: Data from 1999</w:t></w:r><w:bookmarkEnd w:id="0"/></w:p>"#,
        r#"<w:p><w:r><w:t>Figure </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> SEQ Figure \c </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>99</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t>: Repeat</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> SEQ Figure \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>3</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF _Ref1 \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Figure 1: Data from 1999</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let (out, rep) = sync_native_xrefs(doc).unwrap();
    verify_well_formed_xml(&out).unwrap();
    assert!(rep.seq_updated >= 1);
    assert!(
        out.contains("Figure 2: Data from 1999"),
        "must update first number, not 1999: {out}"
    );
    assert!(
        !out.contains("Data from 2"),
        "trailing number 1999 must stay untouched: {out}"
    );

    // 2. sync_figures_auto_with_opts handles SEQ + REF without corrupting trailing numbers
    let fig_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:bookmarkStart w:id="0" w:name="_RefA"/><w:r><w:t>Figure 5: Year 2024</w:t></w:r><w:bookmarkEnd w:id="0"/></w:p>"#,
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF _RefA \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Figure 5: Year 2024</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let (fig_out, _) = sync_figures_auto_with_opts(
        fig_doc,
        FigureScope::Main,
        &EditOptions::default(),
        &XrefOptions::default(),
    )
    .unwrap();
    assert!(fig_out.contains("Figure 1: Year 2024"), "got: {fig_out}");

    // 3. Equation detection skips w:del / mc:Fallback / w:txbxContent
    let eq_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><w:body>"#,
        r#"<w:p><m:oMathPara><m:oMath><m:r><m:t>E=mc^2</m:t></m:r><w:del w:id="1" w:author="A"><m:r><m:t>(99)</m:t></m:r></w:del></m:oMath></m:oMathPara><mc:AlternateContent><mc:Choice Requires="wps"><w:r><w:t>(1)</w:t></w:r></mc:Choice><mc:Fallback><w:r><w:t>(88)</w:t></w:r></mc:Fallback></mc:AlternateContent></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(eq_doc).unwrap();
    let eqs = detect_equation_blocks_with_opts(eq_doc, &idx, &XrefOptions::default()).unwrap();
    assert_eq!(eqs.len(), 1);
    assert_eq!(
        eqs[0].number, 1,
        "must read Choice (1), not del (99) or Fallback (88)"
    );
}

#[test]
fn xref_front_matter_sync_fixes() {
    let source = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Title"/><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr><w:ins w:id="2" w:author="Ed"><w:r w:rsidR="00112233"><w:t>Paper </w:t></w:r><w:r w:rsidR="00445566"><w:rPr><w:rPrChange w:id="3" w:author="Ed"><w:rPr><w:vertAlign w:val="superscript"/></w:rPr></w:rPrChange></w:rPr><w:t>Title</w:t></w:r></w:ins></w:p>"#,
        r#"<w:p><w:hyperlink r:id="rId9"><w:r w:rsidR="00111111"><w:t>Ali</w:t></w:r><w:r w:rsidR="00222222"><w:t>ce</w:t></w:r></w:hyperlink><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:footnoteReference w:id="7"/></w:r></w:p>"#,
        r#"<w:p><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:t>Department of Atmospheric Science</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Superscript formula x</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r><w:r><w:t> in body text</w:t></w:r></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let snap = extract_front_matter(source, 10);
    assert!(snap.title.is_some());
    assert!(snap.author_block.is_some());
    assert_eq!(snap.affiliations.len(), 1);

    let target = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:ins w:id="50" w:author="Ed"><w:r><w:t>Old Title</w:t></w:r></w:ins></w:p>"#,
        r#"<w:p><w:r><w:t>Old Author</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>1 Old University</w:t></w:r></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let (out, rep) =
        sync_front_matter_paragraphs(source, target, &FrontMatterSyncOptions::default()).unwrap();
    verify_well_formed_xml(&out).unwrap();
    assert!(!rep.in_sync);
    assert!(
        out.contains("xmlns:mc="),
        "missing root xmlns synced: {out}"
    );
    assert!(
        !out.contains("<w:hyperlink"),
        "dangling hyperlink unwrapped: {out}"
    );
    assert!(
        !out.contains("footnoteReference"),
        "dangling note ref stripped: {out}"
    );
    assert!(
        !out.contains("<w:r></w:r>"),
        "empty wrapper run stripped: {out}"
    );
    assert!(
        out.contains("Ali") && out.contains("ce"),
        "hyperlink inner text retained: {out}"
    );
    assert!(
        out.contains("Department of Atmospheric Science") && !out.contains("Old University"),
        "affiliation replaced: {out}"
    );
    assert!(
        !out.contains("<w:sectPr><w:pgSz"),
        "copied sectPr stripped: {out}"
    );
    assert!(out.contains("Paper Title") || (out.contains("Paper ") && out.contains("Title")));
    // Remapped rev IDs must be strictly > 50
    assert!(
        !out.contains(r#"w:id="2""#),
        "rev ID colliding with target must be remapped: {out}"
    );

    let (_, re_sync_rep) =
        sync_front_matter_paragraphs(source, &out, &FrontMatterSyncOptions::default()).unwrap();
    assert!(
        re_sync_rep.in_sync,
        "re-syncing synced output must report in_sync: {re_sync_rep:?}"
    );
}

#[test]
fn split_outline_lvl9_sectpr_before_textbox_and_table_dedup() {
    // 1. Pre-seeded Heading1 with inline outlineLvl="9" must NOT split; inline outlineLvl inside w:pPrChange/w:txbxContent ignored;
    //    inline sectPr preceding a textbox in the last paragraph is preserved; plan_by_ranges avoids duplicating tables.
    let styles = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Heading1"><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style></w:styles>"#;
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Sec 1</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:outlineLvl w:val="9"/></w:pPr><w:r><w:t>Fake H1</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pPrChange w:id="1" w:author="A"><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:pPrChange><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr><w:r><w:pict><v:shape><v:textbox><w:txbxContent><w:p><w:pPr><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>TxbxText</w:t></w:r></w:p></w:txbxContent></v:textbox></v:shape></w:pict></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Sec 2</w:t></w:r></w:p>"#,
        r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Row1</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let src = TestPkg::default()
        .with_str("[Content_Types].xml", MIN_CT)
        .with_str("word/document.xml", doc)
        .with_str("word/styles.xml", styles);

    let (_, outs) = split_package(
        &src,
        &SplitOptions {
            by: Some(SplitByKind::Heading1),
            ranges: None,
            prefix: "h".to_string(),
        },
        || Ok(src.clone()),
    )
    .unwrap();
    assert_eq!(
        outs.len(),
        2,
        "outlineLvl=9 and pPrChange/txbx outlineLvl=0 must not split"
    );
    let d0 = outs[0]
        .package
        .read_part_string("word/document.xml")
        .unwrap();
    assert!(d0.contains("Fake H1"));
    assert!(
        d0.contains(r#"<w:pgSz w:w="11906" w:h="16838"/>"#),
        "inline sectPr before textbox preserved: {d0}"
    );

    // plan_by_ranges table deduplication across adjacent ranges
    let (_, range_outs) = split_package(
        &src,
        &SplitOptions {
            by: None,
            ranges: Some("p0..p5,p4..p5".to_string()),
            prefix: "r".to_string(),
        },
        || Ok(src.clone()),
    )
    .unwrap();
    let r0 = range_outs[0]
        .package
        .read_part_string("word/document.xml")
        .unwrap();
    let r1 = range_outs[1]
        .package
        .read_part_string("word/document.xml")
        .unwrap();
    assert_eq!(
        r0.matches("Row1").count() + r1.matches("Row1").count(),
        1,
        "table must appear in exactly one slice"
    );
}

#[test]
fn split_pruning_charts_embeddings_notes_comments_and_complex_fields() {
    let ct = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
        r#"<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>"#,
        r#"<Default Extension="xml" ContentType="application/xml"/>"#,
        r#"<Default Extension="png" ContentType="image/png"/>"#,
        r#"<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>"#,
        r#"<Override PartName="/word/charts/chart1.xml" ContentType="application/vnd.openxmlformats-officedocument.drawingml.chart+xml"/>"#,
        r#"<Override PartName="/word/embeddings/sheet1.xlsx" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"/>"#,
        r#"</Types>"#,
    );
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart"><w:body>"#,
        // Sec 1: has chart1 + unbalanced complex field begin + intact comment range whose ref is in Sec 2
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Sec 1</w:t></w:r><w:r><w:drawing><c:chart r:id="rIdChart"/></w:drawing></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> REF x </w:instrText></w:r><w:commentRangeStart w:id="10"/><w:r><w:t>SplitCmt</w:t></w:r><w:commentRangeEnd w:id="10"/></w:p>"#,
        r#"<w:p><w:pPr><w:sectPr><w:headerReference w:type="default" r:id="rIdHdr"/><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr></w:p>"#,
        // Sec 2: Link-to-Previous (no headerReference!), closes cross-boundary field & commentReference 10, adds endnote comment 20
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Sec 2</w:t></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Val</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:commentReference w:id="10"/></w:r><w:r><w:endnoteReference w:id="1"/></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr></w:p>"#,
        // Sec 3: Also Link-to-Previous (inherits header1 across Slice 2 -> Slice 3!)
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Sec 3</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
    );
    let doc_rels = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
        r#"<Relationship Id="rIdHdr" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>"#,
        r#"<Relationship Id="rIdChart" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart" Target="charts/chart1.xml"/>"#,
        r#"<Relationship Id="rIdEn" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/endnotes" Target="endnotes.xml"/>"#,
        r#"<Relationship Id="rIdCmt" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="comments.xml"/>"#,
        r#"<Relationship Id="rIdCmtExt" Type="http://schemas.microsoft.com/office/2011/relationships/commentsExtended" Target="commentsExtended.xml"/>"#,
        r#"</Relationships>"#,
    );
    let chart_rels = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
        r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/package" Target="../embeddings/sheet1.xlsx"/>"#,
        r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/chart_img.png"/>"#,
        r#"</Relationships>"#,
    );
    let hdr = r#"<?xml version="1.0" encoding="UTF-8"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:commentRangeStart w:id="30"/><w:r><w:t>Hdr</w:t></w:r><w:commentRangeEnd w:id="30"/><w:r><w:commentReference w:id="30"/></w:r></w:p></w:hdr>"#;
    let endnotes = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:endnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:endnote w:type="separator" w:id="-1"><w:p/></w:endnote>"#,
        r#"<w:endnote w:id="1"><w:p><w:commentRangeStart w:id="20"/><w:r><w:t>EN</w:t></w:r><w:commentRangeEnd w:id="20"/><w:r><w:commentReference w:id="20"/></w:r></w:p></w:endnote>"#,
        r#"</w:endnotes>"#,
    );
    let comments = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:comment w:id="10"><w:p w14:paraId="11111111"><w:r><w:t>BodyCmt</w:t></w:r></w:p></w:comment>"#,
        r#"<w:comment w:id="20"><w:p w14:paraId="22222222"><w:r><w:t>EndnoteCmt</w:t></w:r></w:p></w:comment>"#,
        r#"<w:comment w:id="30"><w:p w14:paraId="33333333"><w:r><w:t>HeaderCmt</w:t></w:r></w:p></w:comment>"#,
        r#"</w:comments>"#,
    );
    let comments_ext = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w15:commentsEx xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml">"#,
        r#"<w15:commentEx w15:paraId="11111111" w15:done="0"/>"#,
        r#"<w15:commentEx w15:paraId="22222222" w15:paraIdParent="11111111" w15:done="0"/>"#,
        r#"<w15:commentEx w15:paraId="33333333" w15:done="0"/>"#,
        r#"</w15:commentsEx>"#,
    );

    let src = TestPkg::default()
        .with_str("[Content_Types].xml", ct)
        .with_str("word/document.xml", doc)
        .with_str("word/_rels/document.xml.rels", doc_rels)
        .with_str("word/header1.xml", hdr)
        .with_str(
            "word/charts/chart1.xml",
            r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><c:spPr><a:blipFill><a:blip r:embed="rId2"/></a:blipFill></c:spPr></c:chartSpace>"#,
        )
        .with_str("word/charts/_rels/chart1.xml.rels", chart_rels)
        .with_bytes("word/embeddings/sheet1.xlsx", vec![9, 8, 7])
        .with_bytes("word/media/chart_img.png", vec![4, 5, 6])
        .with_str("word/endnotes.xml", endnotes)
        .with_str("word/comments.xml", comments)
        .with_str("word/commentsExtended.xml", comments_ext);

    let (_, outs) = split_package(
        &src,
        &SplitOptions {
            by: Some(SplitByKind::Section),
            ranges: None,
            prefix: "sec".to_string(),
        },
        || Ok(src.clone()),
    )
    .unwrap();
    assert_eq!(outs.len(), 3);

    // Slice 1: keeps chart/embedding/chart_img, closes unbalanced field, restores commentReference 10, keeps HeaderCmt 30
    assert!(outs[0].package.has_part("word/charts/chart1.xml"));
    assert!(outs[0].package.has_part("word/embeddings/sheet1.xlsx"));
    assert!(outs[0].package.has_part("word/media/chart_img.png"));
    let d0 = outs[0]
        .package
        .read_part_string("word/document.xml")
        .unwrap();
    verify_well_formed_xml(&d0).unwrap();
    assert!(
        d0.contains(r#"w:fldCharType="end""#),
        "unclosed field must be closed: {d0}"
    );
    assert!(
        d0.contains(r#"<w:commentReference w:id="10"/>"#),
        "restored missing commentReference: {d0}"
    );

    // Slice 2: prunes chart1/embedding/chart_img, inherits header1, strips dangling commentReference 10, keeps endnote comment 20 & header comment 30, reparents 22222222 since 11111111 was pruned
    assert!(!outs[1].package.has_part("word/charts/chart1.xml"));
    assert!(!outs[1].package.has_part("word/embeddings/sheet1.xlsx"));
    assert!(!outs[1].package.has_part("word/media/chart_img.png"));
    assert!(outs[1].package.has_part("word/header1.xml"));
    let d1 = outs[1]
        .package
        .read_part_string("word/document.xml")
        .unwrap();
    verify_well_formed_xml(&d1).unwrap();
    assert!(
        !d1.contains(r#"w:fldCharType="separate""#),
        "orphan separate stripped: {d1}"
    );
    assert!(
        !d1.contains(r#"<w:commentReference w:id="10"/>"#),
        "dangling ref 10 stripped: {d1}"
    );
    let ext1 = outs[1]
        .package
        .read_part_string("word/commentsExtended.xml")
        .unwrap();
    assert!(ext1.contains("22222222"));
    assert!(
        !ext1.contains(r#"w15:paraIdParent="11111111""#),
        "dropped parent ref stripped: {ext1}"
    );

    // Slice 3: ALSO inherits header1 across Slice 2 -> Slice 3!
    assert!(outs[2].package.has_part("word/header1.xml"));
    let d2 = outs[2]
        .package
        .read_part_string("word/document.xml")
        .unwrap();
    assert!(
        d2.contains(r#"<w:headerReference w:type="default" r:id="rIdHdr"/>"#),
        "got: {d2}"
    );
}

#[test]
fn merge_switches_relids_revisions_lvloverride_quotes_xmlns_and_self_closing_roots() {
    let self_closing_ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#;
    let self_closing_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"/>"#;
    let base_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:bookmarkStart w:id="0" w:name="_Ref1"/><w:moveFromRangeStart w:id="5" w:name="mv1"/><w:r><w:t>Base</w:t></w:r><w:moveFromRangeEnd w:id="5"/><w:bookmarkEnd w:id="0"/></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let base_styles = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type='paragraph' w:styleId='ParentStyle'><w:name w:val='Parent'/><w:rPr><w:color w:val='0000FF'/></w:rPr></w:style></w:styles>"#;
    let base_num = r#"<?xml version="1.0" encoding="UTF-8"?><w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;
    let base_fn = r#"<?xml version="1.0" encoding="UTF-8"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;

    let part_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:v="urn:schemas-microsoft-com:vml" xmlns:o="urn:schemas-microsoft-com:office:office" xmlns:custom='http://example.com?a="1"'>"#,
        r#"<w:body>"#,
        r#"<w:p><w:pPr><w:pStyle w:val='ChildStyle'/><w:numPr><w:ilvl w:val='0'/><w:numId w:val='2'/></w:numPr></w:pPr><w:bookmarkStart w:id='0' w:name='_Ref1'/><w:moveFromRangeStart w:id='5' w:name='mv1'/><w:r><w:t>Target</w:t></w:r><w:moveFromRangeEnd w:id='5'/><w:bookmarkEnd w:id='0'/></w:p>"#,
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF \# 0 _Ref1 \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> HYPERLINK \o "Tip" \l "_Ref1" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Link</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"<w:tbl><w:tr><w:trPr><w:cellIns w:id="5"/></w:trPr><w:tc><w:tcPr><w:cellMerge w:id="6"/></w:tcPr><w:p><w:r><w:pict><v:shape><v:imagedata o:relid='rId1'/></v:shape></w:pict><w:footnoteReference w:id='1'/></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let part_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/vml.png"/></Relationships>"#;
    let part_styles = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:style w:type='paragraph' w:styleId='ParentStyle'><w:name w:val='Parent'/><w:rPr><w:color w:val='FF0000'/></w:rPr></w:style><w:style w:type='paragraph' w:styleId='ChildStyle'><w:name w:val='Child'/><w:basedOn w:val='ParentStyle'/></w:style></w:styles>"#;
    let part_num = r#"<?xml version="1.0" encoding="UTF-8"?><w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml"><w:abstractNum w:abstractNumId='10'><w:lvl w:ilvl='0'><w:numFmt w:val='decimal'/></w:lvl></w:abstractNum><w:num w:numId='2'><w:abstractNumId w:val='10'/><w:lvlOverride w:ilvl='0'><w:lvl w:ilvl='0'><w:pPr><w:pStyle w:val='ParentStyle'/></w:pPr></w:lvl></w:lvlOverride></w:num></w:numbering>"#;
    let part_fn = r#"<?xml version="1.0" encoding="UTF-8"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:id="1"><w:p><w:r><w:t>FN</w:t></w:r></w:p></w:footnote></w:footnotes>"#;

    let mut base = TestPkg::default()
        .with_str("[Content_Types].xml", self_closing_ct)
        .with_str("word/_rels/document.xml.rels", self_closing_rels)
        .with_str("word/document.xml", base_doc)
        .with_str("word/styles.xml", base_styles)
        .with_str("word/numbering.xml", base_num)
        .with_str("word/footnotes.xml", base_fn);
    let part = TestPkg::default()
        .with_str("[Content_Types].xml", MIN_CT)
        .with_str("word/document.xml", part_doc)
        .with_str("word/_rels/document.xml.rels", part_rels)
        .with_str("word/styles.xml", part_styles)
        .with_str("word/numbering.xml", part_num)
        .with_str("word/footnotes.xml", part_fn)
        .with_bytes("word/media/vml.png", vec![1, 2, 3]);

    let rep = merge_packages(
        &mut base,
        &[&part],
        &MergeOptions {
            break_kind: MergeBreakKind::None,
            preserve_styles: true,
        },
    )
    .unwrap();
    assert_eq!(rep.total_media_copied, 1);

    let out_doc = base.read_part_string("word/document.xml").unwrap();
    verify_well_formed_xml(&out_doc).unwrap();
    assert!(
        out_doc.contains("PAGEREF \\# 0 _Ref1_m1 \\h"),
        "got: {out_doc}"
    );
    assert!(
        out_doc.contains(r#"HYPERLINK \o "Tip" \l "_Ref1_m1""#),
        "got: {out_doc}"
    );
    assert!(
        out_doc.contains(r#"xmlns:custom="http://example.com?a=&quot;1&quot;""#),
        "got: {out_doc}"
    );
    // moveFromRange* and cellIns/cellMerge must be remapped strictly above base max_rev_id (5)
    assert!(
        out_doc.contains(r#"<w:moveFromRangeStart w:id='6'"#),
        "got: {out_doc}"
    );
    assert!(
        out_doc.contains(r#"<w:moveFromRangeEnd w:id='6'"#),
        "got: {out_doc}"
    );
    assert!(
        !out_doc.contains(r#"<w:cellIns w:id="5"/>"#),
        "got: {out_doc}"
    );

    let out_styles = base.read_part_string("word/styles.xml").unwrap();
    verify_well_formed_xml(&out_styles).unwrap();
    assert!(out_styles.contains("xmlns:w14="));
    assert!(
        out_styles.contains(r#"w:styleId='ParentStyle_m1'"#)
            || out_styles.contains(r#"w:styleId="ParentStyle_m1""#)
    );

    let out_num = base.read_part_string("word/numbering.xml").unwrap();
    verify_well_formed_xml(&out_num).unwrap();
    assert!(out_num.contains("xmlns:w15="));
    assert!(
        out_num.contains("ParentStyle_m1"),
        "pStyle inside lvlOverride must remap: {out_num}"
    );

    let out_ct = base.read_part_string("[Content_Types].xml").unwrap();
    verify_well_formed_xml(&out_ct).unwrap();
    let out_rels = base
        .read_part_string("word/_rels/document.xml.rels")
        .unwrap();
    verify_well_formed_xml(&out_rels).unwrap();
    let out_fn = base.read_part_string("word/footnotes.xml").unwrap();
    verify_well_formed_xml(&out_fn).unwrap();
}

#[test]
fn xref_figure_pairs_drawing_containing_textbox_and_toc_no_duplicate_sectpr() {
    // 1. Drawing paragraph containing an embedded textbox paragraph must still pair with following caption
    let fig_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>"#,
        r#"<w:p><w:r><w:drawing><wp:inline><a:graphic><a:graphicData><wps:wsp><wps:txbx><w:txbxContent><w:p><w:r><w:t>Axis Label</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Figure 1: Plot with textbox axis label.</w:t></w:r></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(fig_doc).unwrap();
    let figs =
        detect_figure_blocks_with_opts(fig_doc, &idx, FigureScope::Main, &XrefOptions::default())
            .unwrap();
    assert_eq!(figs.len(), 1);
    assert_eq!(
        figs[0].drawing_para,
        Some(0),
        "caption must pair with drawing paragraph despite nested textbox paragraph"
    );

    // 2. Multi-paragraph TOC with visible prefix and <w:sectPr> on first para must move sectPr once, not duplicate it
    let toc_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr><w:r><w:t>Contents: </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \o "1-3" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r></w:p><w:p><w:r><w:t>Old</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>1. Intro</w:t></w:r></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let (toc_out, _) = sync_toc_fields(toc_doc, None).unwrap();
    verify_well_formed_xml(&toc_out).unwrap();
    assert_eq!(
        toc_out
            .matches(r#"<w:pgSz w:w="11906" w:h="16838"/>"#)
            .count(),
        1,
        "sectPr must not be duplicated across prefix and last TOC para: {toc_out}"
    );
}

#[test]
fn split_repairs_textbox_field_locally_and_inherits_internal_sect_link_to_prev() {
    // 1. Unbalanced complex field inside a textbox must be closed in its textbox para, not in an unrelated body para
    let txbx_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Ch 1</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:pict><v:shape><v:textbox><w:txbxContent><w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> REF x </w:instrText></w:r></w:p></w:txbxContent></v:textbox></v:shape></w:pict></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Body Tail</w:t></w:r></w:p>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let txbx_src = TestPkg::default()
        .with_str("[Content_Types].xml", MIN_CT)
        .with_str("word/document.xml", txbx_doc);
    let (_, txbx_outs) = split_package(
        &txbx_src,
        &SplitOptions {
            by: Some(SplitByKind::Heading1),
            ranges: None,
            prefix: "tb".to_string(),
        },
        || Ok(txbx_src.clone()),
    )
    .unwrap();
    let d0 = txbx_outs[0]
        .package
        .read_part_string("word/document.xml")
        .unwrap();
    let d0_idx = DocumentIndex::parse(&d0).unwrap();
    assert!(
        d0_idx.orphan_fld_chars.is_empty() && d0_idx.fields.iter().all(|f| f.balanced),
        "textbox field must be balanced without emitting stray body orphan: orphans={:?}, fields={:?}, xml={d0}",
        d0_idx.orphan_fld_chars,
        d0_idx.fields
    );

    // 2. Multi-section Slice 2 whose internal sectPr uses Link-to-Previous must inherit header1 from Slice 1
    let ms_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Ch 1</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:sectPr><w:headerReference w:type="default" r:id="rIdH1"/><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Ch 2</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr></w:p>"#,
        r#"<w:p><w:r><w:t>Sec 3 text</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:headerReference w:type="default" r:id="rIdH2"/><w:pgSz w:w="12240" w:h="15840"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let ms_rels = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
        r#"<Relationship Id="rIdH1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>"#,
        r#"<Relationship Id="rIdH2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header2.xml"/>"#,
        r#"</Relationships>"#,
    );
    let ms_src = TestPkg::default()
        .with_str("[Content_Types].xml", MIN_CT)
        .with_str("word/document.xml", ms_doc)
        .with_str("word/_rels/document.xml.rels", ms_rels)
        .with_str("word/header1.xml", r#"<?xml version="1.0" encoding="UTF-8"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>H1</w:t></w:r></w:p></w:hdr>"#)
        .with_str("word/header2.xml", r#"<?xml version="1.0" encoding="UTF-8"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>H2</w:t></w:r></w:p></w:hdr>"#);
    let (_, ms_outs) = split_package(
        &ms_src,
        &SplitOptions {
            by: Some(SplitByKind::Heading1),
            ranges: None,
            prefix: "ms".to_string(),
        },
        || Ok(ms_src.clone()),
    )
    .unwrap();
    assert_eq!(ms_outs.len(), 2);
    assert!(
        ms_outs[1].package.has_part("word/header1.xml"),
        "Slice 2 internal section inherits header1 via Link-to-Previous"
    );
    let ms_d1 = ms_outs[1]
        .package
        .read_part_string("word/document.xml")
        .unwrap();
    assert!(
        ms_d1.contains(r#"<w:headerReference w:type="default" r:id="rIdH1"/>"#),
        "internal sectPr must inherit rIdH1: {ms_d1}"
    );
}

#[test]
fn merge_remaps_rstyle_inside_abstract_num_and_lvl_override() {
    let base_doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Base</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
    let base_styles = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="character" w:styleId="NumChar"><w:name w:val="NumChar"/><w:rPr><w:b/></w:rPr></w:style></w:styles>"#;

    let part_doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="5"/></w:numPr></w:pPr><w:r><w:t>Item</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
    let part_styles = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="character" w:styleId="NumChar"><w:name w:val="NumChar"/><w:rPr><w:i/></w:rPr></w:style></w:styles>"#;
    let part_num = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:abstractNum w:abstractNumId="1"><w:lvl w:ilvl="0"><w:rPr><w:rStyle w:val="NumChar"/></w:rPr></w:lvl></w:abstractNum>"#,
        r#"<w:num w:numId="5"><w:abstractNumId w:val="1"/><w:lvlOverride w:ilvl="0"><w:lvl w:ilvl="0"><w:rPr><w:rStyle w:val="NumChar"/></w:rPr></w:lvl></w:lvlOverride></w:num>"#,
        r#"</w:numbering>"#,
    );

    let mut base = TestPkg::default()
        .with_str("[Content_Types].xml", MIN_CT)
        .with_str("word/document.xml", base_doc)
        .with_str("word/styles.xml", base_styles);
    let part = TestPkg::default()
        .with_str("[Content_Types].xml", MIN_CT)
        .with_str("word/document.xml", part_doc)
        .with_str("word/styles.xml", part_styles)
        .with_str("word/numbering.xml", part_num);

    merge_packages(
        &mut base,
        &[&part],
        &MergeOptions {
            break_kind: MergeBreakKind::None,
            preserve_styles: true,
        },
    )
    .unwrap();

    let out_num = base.read_part_string("word/numbering.xml").unwrap();
    assert_eq!(
        out_num.matches(r#"w:val="NumChar_m1""#).count(),
        2,
        "both abstractNum and lvlOverride rStyle must remap to NumChar_m1: {out_num}"
    );
}
