use wordx_review::diff::diff_documents;
use wordx_review::edit::{EditOptions, ParaSelector, edit_delete_paragraph, edit_replace_text};
use wordx_review::edit_split::{SplitParaOptions, edit_split_paragraph};
use wordx_review::layout::{
    NoteNumberFormat, NotePropsSpec, NoteRestart, SectionBreakKind, insert_section_break,
    list_sections, set_note_props, wrap_range_as_landscape_section,
};
use wordx_review::rich::{RichMode, compile_inline_xml};
use wordx_review::textbox::{TextboxSelector, replace_textbox_text};
use wordx_review::track::reopen_ins_tag_with_id;
use wordx_review::{NoteKind, RevisionFilter, accept_all_revisions, reject_revisions};
use wordx_span::{DocumentIndex, OMML_NS_URI, RunStyle, verify_well_formed_xml};

#[test]
fn layout_landscape_wrap_no_panic_when_final_sectpr_precedes_end_para() {
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:sectPr><w:type w:val="evenPage"/><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr></w:pPr><w:r><w:t>Sec 0</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Tail para</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let updated =
        wrap_range_as_landscape_section(doc, &ParaSelector::Index(1), &ParaSelector::Index(1))
            .unwrap();
    verify_well_formed_xml(&updated).unwrap();
    let secs = list_sections(&updated).unwrap();
    assert_eq!(secs.len(), 2);
    assert_eq!(secs[0].section_type.as_deref(), Some("evenPage"));
    assert_eq!(secs[1].orientation, "landscape");
    assert!(secs[1].is_body_trailing);

    // When end_para itself carries an inline <w:sectPr>, reuse that slot instead of
    // leaving end_para portrait and inserting an empty landscape section after it.
    let doc_inline_end = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:t>Sec 0</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr></w:pPr><w:r><w:t>Target</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Sec 1</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let updated_inline = wrap_range_as_landscape_section(
        doc_inline_end,
        &ParaSelector::Index(1),
        &ParaSelector::Index(1),
    )
    .unwrap();
    verify_well_formed_xml(&updated_inline).unwrap();
    let secs_inline = list_sections(&updated_inline).unwrap();
    assert_eq!(secs_inline.len(), 3, "{updated_inline}");
    assert_eq!(secs_inline[0].orientation, "portrait");
    assert_eq!(secs_inline[1].orientation, "landscape");
    assert_eq!(secs_inline[2].orientation, "portrait");
    let idx_inline = DocumentIndex::parse(&updated_inline).unwrap();
    assert!(
        idx_inline
            .paragraphs
            .iter()
            .find(|p| p.final_text == "Target")
            .is_some_and(|p| secs_inline[1].para_idx == Some(p.index)),
        "Target para must belong to the landscape section: {updated_inline}"
    );
}

#[test]
fn layout_nested_table_does_not_inject_sectpr_inside_tc_and_preserves_type() {
    let doc_nested = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:tbl><w:tr><w:tc>"#,
        r#"<w:p><w:r><w:t>Outer</w:t></w:r></w:p>"#,
        r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Inner</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        r#"</w:tc></w:tr></w:tbl>"#,
        r#"<w:p><w:r><w:t>After table</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    // p1 is inside the nested <w:tbl>.
    let land = wrap_range_as_landscape_section(
        doc_nested,
        &ParaSelector::Index(1),
        &ParaSelector::Index(1),
    )
    .unwrap();
    verify_well_formed_xml(&land).unwrap();
    let idx = DocumentIndex::parse(&land).unwrap();
    assert!(
        idx.paragraphs
            .iter()
            .filter(|p| p.in_table)
            .all(|p| !p.span.slice(&land).contains("<w:sectPr")),
        "sectPr injected inside table cell: {land}"
    );

    let brk = insert_section_break(
        doc_nested,
        &ParaSelector::Index(1),
        SectionBreakKind::Continuous,
    )
    .unwrap();
    verify_well_formed_xml(&brk).unwrap();
    let idx_b = DocumentIndex::parse(&brk).unwrap();
    assert!(
        idx_b
            .paragraphs
            .iter()
            .filter(|p| p.in_table)
            .all(|p| !p.span.slice(&brk).contains("<w:sectPr")),
        "sectPr injected inside table cell: {brk}"
    );

    // Inline <w:sectPr> with <w:type w:val="oddPage"/> before after_para must not be overwritten.
    let doc_inline = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:sectPr><w:type w:val="oddPage"/><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr><w:r><w:t>Sec 0</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Sec 1</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let brk2 = insert_section_break(
        doc_inline,
        &ParaSelector::Index(1),
        SectionBreakKind::Continuous,
    )
    .unwrap();
    verify_well_formed_xml(&brk2).unwrap();
    let secs = list_sections(&brk2).unwrap();
    assert_eq!(secs.len(), 3);
    assert_eq!(secs[0].section_type.as_deref(), Some("oddPage"));
    assert_eq!(secs[2].section_type.as_deref(), Some("continuous"));
}

#[test]
fn layout_find_body_section_slots_ignores_ppr_change_and_patches_settings_cleanly() {
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:pPrChange w:id="10" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:pPr><w:sectPr><w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/></w:sectPr></w:pPr></w:pPrChange></w:pPr><w:r><w:t>Body</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let secs = list_sections(doc).unwrap();
    assert_eq!(secs.len(), 1);
    assert_eq!(secs[0].orientation, "portrait");

    // 1. Default-namespace self-closing <settings xmlns="..."/>.
    let self_closing_settings = r#"<?xml version="1.0" encoding="UTF-8"?><settings xmlns="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;
    let res1 = set_note_props(
        doc,
        Some(self_closing_settings),
        &NotePropsSpec {
            kind: NoteKind::Footnote,
            section_idx: None,
            restart: Some(NoteRestart::EachSect),
            num_fmt: Some(NoteNumberFormat::LowerRoman),
            num_start: Some(1),
        },
    )
    .unwrap();
    let s1 = res1.updated_settings_xml.unwrap();
    verify_well_formed_xml(&s1).unwrap();
    assert!(s1.contains("</settings>"));
    assert!(s1.contains("<footnotePr>"));

    // 2. 7 CT_Settings elements (e.g. forceUpgrade) + mc:Fallback ignored.
    let settings_mc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:settings xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<mc:AlternateContent><mc:Choice Requires="w15"><w:forceUpgrade/></mc:Choice>"#,
        r#"<mc:Fallback><w:footnotePr><w:numFmt w:val="decimal"/></w:footnotePr><w:compat/></mc:Fallback></mc:AlternateContent>"#,
        r#"</w:settings>"#,
    );
    let res2 = set_note_props(
        doc,
        Some(settings_mc),
        &NotePropsSpec {
            kind: NoteKind::Footnote,
            section_idx: None,
            restart: Some(NoteRestart::EachPage),
            num_fmt: None,
            num_start: None,
        },
    )
    .unwrap();
    let s2 = res2.updated_settings_xml.unwrap();
    verify_well_formed_xml(&s2).unwrap();
    let fn_pos = s2.find("<w:footnotePr>").unwrap();
    let ac_pos = s2.find("<mc:AlternateContent>").unwrap();
    assert!(fn_pos < ac_pos, "{s2}");

    // 3. All 7 CT_Settings elements appear after footnotePr/endnotePr in order.
    for elem in [
        "forceUpgrade",
        "captions",
        "readModeInkLockDown",
        "smartTagType",
        "schemaLibrary",
        "shapeDefaults",
        "doNotEmbedSmartTags",
    ] {
        let s_in = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:{elem}/></w:settings>"#
        );
        let r_en = set_note_props(
            doc,
            Some(&s_in),
            &NotePropsSpec {
                kind: NoteKind::Endnote,
                section_idx: None,
                restart: Some(NoteRestart::Continuous),
                num_fmt: None,
                num_start: None,
            },
        )
        .unwrap();
        let out = r_en.updated_settings_xml.unwrap();
        verify_well_formed_xml(&out).unwrap();
        assert!(
            out.find("<w:endnotePr>").unwrap() < out.find(&format!("<w:{elem}/>")).unwrap(),
            "endnotePr must precede {elem}: {out}"
        );
    }
}

#[test]
fn edit_delete_paragraph_guards_nested_tbl_trailing_and_txbx_tc_and_deletes_ins_omath() {
    let doc_tbl = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:tbl><w:tr><w:tc>"#,
        r#"<w:p><w:r><w:t>Lead</w:t></w:r></w:p>"#,
        r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Inner</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        r#"<w:p><w:r><w:t>Trailing</w:t></w:r></w:p>"#,
        r#"</w:tc></w:tr></w:tbl>"#,
        r#"</w:body></w:document>"#,
    );
    let idx_tbl = DocumentIndex::parse(doc_tbl).unwrap();
    // p2 is the sole trailing <w:p> after the nested <w:tbl>.
    assert!(
        edit_delete_paragraph(
            doc_tbl,
            &idx_tbl,
            &ParaSelector::Index(2),
            &EditOptions::default()
        )
        .is_err()
    );
    // p0 before the nested <w:tbl> can still be deleted untracked because p2 trails it.
    let (u_lead_del, _) = edit_delete_paragraph(
        doc_tbl,
        &idx_tbl,
        &ParaSelector::Index(0),
        &EditOptions::default(),
    )
    .unwrap();
    verify_well_formed_xml(&u_lead_del).unwrap();

    // Sole <w:p> inside <w:tc> inside <w:txbxContent> must be guarded untracked.
    let doc_txbx_tbl = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:v="urn:schemas-microsoft-com:vml"><w:body>"#,
        r#"<w:p><w:r><w:pict><v:shape id="s1"><v:textbox><w:txbxContent>"#,
        r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell in box</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        r#"</w:txbxContent></v:textbox></v:shape></w:pict></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx_tt = DocumentIndex::parse(doc_txbx_tbl).unwrap();
    assert!(
        edit_delete_paragraph(
            doc_txbx_tbl,
            &idx_tt,
            &ParaSelector::Index(1),
            &EditOptions::default()
        )
        .is_err()
    );

    // Tracked deletion of paragraph containing <w:ins><m:oMath>...</m:oMath></w:ins>.
    let doc_ins_math = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
        r#"<w:p><w:ins w:id="5" w:author="Alice" w:date="2026-11-01T00:00:00Z"><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:ins></w:p>"#,
        r#"<w:p><w:ins w:id="6" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>one</w:t></w:r><m:oMath><m:r><m:t>y</m:t></m:r></m:oMath><w:r><w:t>two</w:t></w:r></w:ins></w:p>"#,
        r#"<w:p><w:ins w:id="7" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>head </w:t></w:r><m:oMath><m:r><m:t>z</m:t></m:r></m:oMath><w:r><w:drawing/></w:r></w:ins></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let opts_tr = EditOptions {
        track_changes: true,
        author: "Reviewer".to_string(),
        date_iso: Some("2026-12-26T00:00:00Z".to_string()),
        ..EditOptions::default()
    };
    let idx_im = DocumentIndex::parse(doc_ins_math).unwrap();
    let (u_im0, _) =
        edit_delete_paragraph(doc_ins_math, &idx_im, &ParaSelector::Index(0), &opts_tr).unwrap();
    verify_well_formed_xml(&u_im0).unwrap();
    let p0_im = DocumentIndex::parse(&u_im0).unwrap();
    assert!(p0_im.math_spans.iter().all(|m| m.para_idx != Some(0)));
    assert!(!u_im0.contains(r#"<w:ins w:id="5""#));

    let (u_im1, _) =
        edit_delete_paragraph(doc_ins_math, &idx_im, &ParaSelector::Index(1), &opts_tr).unwrap();
    verify_well_formed_xml(&u_im1).unwrap();
    let p1_im = DocumentIndex::parse(&u_im1).unwrap();
    assert!(p1_im.math_spans.iter().all(|m| m.para_idx != Some(1)));
    assert!(p1_im.revision_stats.duplicate_rev_ids.is_empty());

    let (u_im2, _) =
        edit_delete_paragraph(doc_ins_math, &idx_im, &ParaSelector::Index(2), &opts_tr).unwrap();
    verify_well_formed_xml(&u_im2).unwrap();
    let p2_im = DocumentIndex::parse(&u_im2).unwrap();
    assert!(p2_im.math_spans.iter().all(|m| m.para_idx != Some(2)));
    assert!(u_im2.contains("<w:drawing/>"));
    assert!(p2_im.revision_stats.duplicate_rev_ids.is_empty());
}

#[test]
fn edit_split_protects_moveto_smarttag_customxml_and_escapes_single_quoted_attrs() {
    for (label, inner) in [
        (
            "moveTo",
            r#"<w:moveTo w:id="3" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>Hello world</w:t></w:r></w:moveTo>"#,
        ),
        (
            "smartTag",
            r#"<w:smartTag w:element="date"><w:r><w:t>Hello world</w:t></w:r></w:smartTag>"#,
        ),
        (
            "customXml",
            r#"<w:customXml w:element="tag"><w:r><w:t>Hello world</w:t></w:r></w:customXml>"#,
        ),
    ] {
        let doc = format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{inner}</w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(&doc).unwrap();
        let err = edit_split_paragraph(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            &SplitParaOptions {
                anchor: Some("Hello ".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("protected"),
            "{label} anchor split must be refused: {err}"
        );
        let err_off = edit_split_paragraph(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            &SplitParaOptions {
                char_offset: Some(5),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            err_off.to_string().contains("protected"),
            "{label} char_offset split must be refused: {err_off}"
        );
    }

    // Single-quoted attribute containing `"` must be properly escaped on second paragraph.
    let doc_sq = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body>"#,
        r#"<w:p w:rsidR='a"b' w14:paraId="11223344"><w:r><w:t>Hello world</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx_sq = DocumentIndex::parse(doc_sq).unwrap();
    let (u_sq, _) = edit_split_paragraph(
        doc_sq,
        &idx_sq,
        &ParaSelector::Index(0),
        &SplitParaOptions {
            anchor: Some("Hello ".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    verify_well_formed_xml(&u_sq).unwrap();
}

#[test]
fn track_reopen_ins_and_no_rprchange_id_cloning() {
    let tag1 = r#"<w:ins w:author="see w:id='99'" w:id="5" w:date="2026-01-01T00:00:00Z">"#;
    let reopened1 = reopen_ins_tag_with_id(tag1, 42);
    assert!(reopened1.contains(r#"w:id="42""#), "{reopened1}");
    assert!(
        reopened1.contains("see w:id='99'") || reopened1.contains("see w:id=&apos;99&apos;"),
        "{reopened1}"
    );
    assert!(!reopened1.contains(r#"w:id="5""#), "{reopened1}");

    let tag2 = r#"<w:ins w:id = '5' w:author='a"b'>"#;
    let reopened2 = reopen_ins_tag_with_id(tag2, 43);
    assert!(reopened2.contains(r#"w:id="43""#), "{reopened2}");
    verify_well_formed_xml(&format!("{reopened2}</w:ins>")).unwrap();

    // Replacing part of a run carrying <w:rPrChange w:id="8"> must not clone w:id="8".
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
        r#"<w:r><w:rPr><w:b/><w:rPrChange w:id="8" w:author="Alice" w:date="2026-01-01T00:00:00Z"><w:rPr><w:i/></w:rPr></w:rPrChange></w:rPr><w:t>Hello brave world</w:t></w:r>"#,
        r#"</w:p></w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let opts = EditOptions {
        track_changes: true,
        author: "Reviewer".to_string(),
        date_iso: Some("2026-12-26T00:00:00Z".to_string()),
        ..EditOptions::default()
    };
    let (updated, _) = edit_replace_text(
        doc,
        &idx,
        &ParaSelector::Index(0),
        "brave",
        "bold",
        false,
        &opts,
    )
    .unwrap();
    verify_well_formed_xml(&updated).unwrap();
    let idx2 = DocumentIndex::parse(&updated).unwrap();
    assert!(
        idx2.revision_stats.duplicate_rev_ids.is_empty(),
        "duplicate rev ids: {:?}\n{updated}",
        idx2.revision_stats.duplicate_rev_ids
    );
    assert!(!updated.contains("<w:rPrChange"), "{updated}");
}

#[test]
fn rich_preserves_empty_or_unclosed_double_markers_and_unescapes_inside_markup() {
    let p_val =
        compile_inline_xml("p < 0.01**", &RunStyle::default(), RichMode::Markup, None).unwrap();
    assert!(p_val.contains("p &lt; 0.01**"), "{p_val}");

    let p_val_before_italic = compile_inline_xml(
        "p < 0.01** and *italic*",
        &RunStyle::default(),
        RichMode::Markup,
        None,
    )
    .unwrap();
    assert!(
        p_val_before_italic.contains("p &lt; 0.01** and "),
        "{p_val_before_italic}"
    );
    assert!(
        p_val_before_italic.contains("<w:i/><w:iCs/>"),
        "{p_val_before_italic}"
    );

    let dollar_pair = compile_inline_xml(
        "cost $$ today",
        &RunStyle::default(),
        RichMode::Markup,
        None,
    )
    .unwrap();
    assert!(dollar_pair.contains("cost $$ today"), "{dollar_pair}");

    let caret_pair =
        compile_inline_xml("a ^^ b", &RunStyle::default(), RichMode::Markup, None).unwrap();
    assert!(caret_pair.contains("a ^^ b"), "{caret_pair}");

    let escaped_star = compile_inline_xml(
        r"**bold \*star\*** and *it \*x\** and ^a\^b^ and ~c\~d~",
        &RunStyle::default(),
        RichMode::Markup,
        None,
    )
    .unwrap();
    assert!(
        escaped_star.contains("<w:t>bold *star*</w:t>"),
        "{escaped_star}"
    );
    assert!(escaped_star.contains("<w:t>it *x*</w:t>"), "{escaped_star}");
    assert!(escaped_star.contains("<w:t>a^b</w:t>"), "{escaped_star}");
    assert!(escaped_star.contains("<w:t>c~d</w:t>"), "{escaped_star}");

    let quad_dollar =
        compile_inline_xml("$$$$", &RunStyle::default(), RichMode::Markup, None).unwrap();
    assert!(quad_dollar.contains("<w:t>$$$$</w:t>"), "{quad_dollar}");
}

#[test]
fn textbox_protects_fallback_resync_guards_fldsimple_tbl_and_preserves_multiline_tracked() {
    let opts_tr = EditOptions {
        track_changes: true,
        author: "Reviewer".to_string(),
        date_iso: Some("2026-12-26T00:00:00Z".to_string()),
        ..EditOptions::default()
    };

    // 1. Out-of-sync fallback containing <m:oMath> must NOT be overwritten on substring replace,
    //    and fallback_updated must accurately report false.
    let doc_fb_math = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:v="urn:schemas-microsoft-com:vml" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
        r#"<w:p><w:r><mc:AlternateContent>"#,
        r#"<mc:Choice Requires="wps"><w:drawing><wp:anchor><wp:docPr id="2" name="Box1"/><wps:wsp><wps:txbx><w:txbxContent><w:p><w:r><w:t>Draft text</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:anchor></w:drawing></mc:Choice>"#,
        r#"<mc:Fallback><w:pict><v:shape id="s1"><v:textbox><w:txbxContent><w:p><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath><w:r><w:t>Old</w:t></w:r></w:p></w:txbxContent></v:textbox></v:shape></w:pict></mc:Fallback>"#,
        r#"</mc:AlternateContent></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx_fb = DocumentIndex::parse(doc_fb_math).unwrap();
    let (u_fb, rep_fb) = replace_textbox_text(
        doc_fb_math,
        &idx_fb,
        &TextboxSelector::Index(0),
        Some("Draft"),
        "Final",
        false,
        &EditOptions::default(),
    )
    .unwrap();
    assert!(rep_fb.choice_updated);
    assert!(!rep_fb.fallback_updated);
    assert!(u_fb.contains("<m:oMath><m:r><m:t>x</m:t></m:r></m:oMath>"));

    // 2. Whole textbox replace guards <w:fldSimple> and <w:tbl>.
    for (label, inner) in [
        (
            "fldSimple",
            r#"<w:p><w:fldSimple w:instr="REF _Ref1"><w:r><w:t>Fig 1</w:t></w:r></w:fldSimple></w:p>"#,
        ),
        (
            "tbl",
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        ),
    ] {
        let doc = format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:v="urn:schemas-microsoft-com:vml"><w:body><w:p><w:r><w:pict><v:shape id="s1"><v:textbox><w:txbxContent>{inner}</w:txbxContent></v:textbox></v:shape></w:pict></w:r></w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(&doc).unwrap();
        let err = replace_textbox_text(
            &doc,
            &idx,
            &TextboxSelector::Index(0),
            None,
            "Overwrite",
            false,
            &EditOptions::default(),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("equations or citation fields"),
            "{label} should be guarded: {err}"
        );
    }

    // 3. Multi-paragraph tracked whole replacement preserves paragraph separation on reject & accept.
    let doc_multi = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:v="urn:schemas-microsoft-com:vml"><w:body><w:p><w:r><w:pict><v:shape id="s1"><v:textbox><w:txbxContent>"#,
        r#"<w:p><w:r><w:t>Old One</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Old Two</w:t></w:r></w:p>"#,
        r#"</w:txbxContent></v:textbox></v:shape></w:pict></w:r></w:p></w:body></w:document>"#,
    );
    let idx_m = DocumentIndex::parse(doc_multi).unwrap();
    let (u_m, _) = replace_textbox_text(
        doc_multi,
        &idx_m,
        &TextboxSelector::Index(0),
        None,
        "New One",
        false,
        &opts_tr,
    )
    .unwrap();
    verify_well_formed_xml(&u_m).unwrap();
    let idx_u = DocumentIndex::parse(&u_m).unwrap();
    let (accepted, _) = accept_all_revisions(&u_m, &idx_u).unwrap();
    let idx_acc = DocumentIndex::parse(&accepted).unwrap();
    assert_eq!(idx_acc.textboxes[0].text, "New One");
    let (rejected, _) = reject_revisions(&u_m, &idx_u, &RevisionFilter::default(), true).unwrap();
    let idx_rej = DocumentIndex::parse(&rejected).unwrap();
    assert_eq!(idx_rej.textboxes[0].text, "Old One\nOld Two");

    let (u_m2, _) = replace_textbox_text(
        doc_multi,
        &idx_m,
        &TextboxSelector::Index(0),
        None,
        "New One\nNew Two",
        false,
        &opts_tr,
    )
    .unwrap();
    verify_well_formed_xml(&u_m2).unwrap();
    let idx_u2 = DocumentIndex::parse(&u_m2).unwrap();
    let (acc2, _) = accept_all_revisions(&u_m2, &idx_u2).unwrap();
    assert_eq!(
        DocumentIndex::parse(&acc2).unwrap().textboxes[0].text,
        "New One\nNew Two"
    );
    let (rej2, _) = reject_revisions(&u_m2, &idx_u2, &RevisionFilter::default(), true).unwrap();
    assert_eq!(
        DocumentIndex::parse(&rej2).unwrap().textboxes[0].text,
        "Old One\nOld Two"
    );
}

#[test]
fn diff_documents_adds_xmlns_m_for_inserted_omml_and_strips_foreign_sectpr() {
    // old_doc has NO xmlns:m declaration.
    let old_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:t>Anchor</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let new_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
        r#"<w:p><w:r><w:t>Anchor</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="BodyText"/><w:sectPr><w:headerReference w:type="default" r:id="rId99"/><w:pgSz w:w="16838" w:h="11906"/></w:sectPr></w:pPr><w:r><w:t>Formula </w:t></w:r><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p>"#,
        r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let (diffed, rep) =
        diff_documents(old_doc, new_doc, "Reviewer", Some("2026-12-26T00:00:00Z")).unwrap();
    assert_eq!(rep.paragraphs_inserted, 1);
    verify_well_formed_xml(&diffed).unwrap();
    assert!(
        diffed.contains(&format!(r#"xmlns:m="{OMML_NS_URI}""#)),
        "missing xmlns:m on diffed doc: {diffed}"
    );
    assert!(
        !diffed.contains("rId99"),
        "foreign <w:sectPr> was copied across documents: {diffed}"
    );
    let idx = DocumentIndex::parse(&diffed).unwrap();
    assert_eq!(idx.math_spans.len(), 1);
    assert_eq!(list_sections(&diffed).unwrap().len(), 1);
}
