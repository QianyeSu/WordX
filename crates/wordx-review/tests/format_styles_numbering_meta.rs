use wordx_review::{
    AddListOptions, AlignKind, BibParaHardeningOptions, FormatPreset, FormatTrackOptions,
    HardenBibliographyStyleOptions, HardenTocStylesOptions, LineNumberStyleSpec, LineSpacingSpec,
    LintProfile, MetaSetSpec, PageLayoutSpec, PaperKind, ParaFormatSpec, ParaScope, ParaSelector,
    RevisionFilter, ScopeQuery, StatsOptions, StyleImportOptions, StyleSpec, TableHAlign,
    TablePreset, TablePropsSpec, TextFormatSpec, TocInsertOptions, TocKind, accept_revisions,
    add_list_items_with_opts, apply_meta_set, audit_font_table, clean_stray_outline_levels,
    clear_direct_formatting, compute_document_stats, create_or_update_style,
    ensure_numbering_in_content_types, ensure_numbering_in_rels, ensure_styles_in_content_types,
    ensure_styles_in_rels, format_page_with_track, format_para,
    format_para_with_clear_tabs_tracked, format_preset_with_track, format_text,
    format_text_with_track, harden_bibliography_paragraphs_with_opts, harden_bibliography_styles,
    harden_toc_styles, import_styles_xml, insert_toc_field_with_opts, inspect_full_metadata,
    lint_document_with_styles, lint_mojibake_rfonts_in_xml, list_numbered_paragraphs,
    list_revisions, parse_custom_properties, parse_styles_heading_levels, reject_revisions,
    replace_font_in_xml, resolve_document_section_spans, restart_list_range,
    sync_line_number_character_style, table_set_props_with_track, table_style_preset_with_track,
    update_section_layout_with_track,
};
use wordx_span::{DocumentIndex, verify_well_formed_xml};

#[test]
fn format_schema_ranks_revisions_fallback_attrs_and_dry_run() {
    // 1. rpr_rank completes 19 missing CT_RPr children in strict schema order.
    let doc_rpr = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
        r#"<w:r><w:rPr><w:b/><w:outline/><w:vanish/><w:shd w:val="clear"/><w:rtl/><w:oMath/><w:rPrChange w:id="1" w:author="A"><w:rPr><w:b/></w:rPr></w:rPrChange></w:rPr><w:t>Text</w:t></w:r>"#,
        r#"</w:p></w:body></w:document>"#,
    );
    let idx_rpr = DocumentIndex::parse(doc_rpr).unwrap();
    let (fmt_rpr, _) = format_text(
        doc_rpr,
        &idx_rpr,
        &ParaScope::Range(0, 1),
        &TextFormatSpec {
            color: Some("FF0000".to_string()),
            size_pt: Some(12.0),
            underline: Some(Some("single".to_string())),
            ..Default::default()
        },
    )
    .unwrap();
    verify_well_formed_xml(&fmt_rpr).unwrap();
    let p = |tag: &str| fmt_rpr.find(tag).unwrap();
    assert!(p("<w:vanish/>") < p("<w:color "));
    assert!(p("<w:color ") < p("<w:sz "));
    assert!(p("<w:szCs ") < p("<w:u "));
    assert!(p("<w:u ") < p("<w:shd "));
    assert!(p("<w:shd ") < p("<w:rtl/>"));
    assert!(p("<w:rtl/>") < p("<w:oMath/>"));
    assert!(p("<w:oMath/>") < p("<w:rPrChange "));

    // 2. ppr_rank orders topLinePunct, mirrorIndents, suppressOverlap, textboxTightWrap.
    let doc_ppr = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:overflowPunct w:val="1"/><w:topLinePunct w:val="1"/><w:contextualSpacing/><w:mirrorIndents/><w:suppressOverlap/><w:textAlignment w:val="auto"/><w:textboxTightWrap w:val="none"/></w:pPr><w:r><w:t>Para</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx_ppr = DocumentIndex::parse(doc_ppr).unwrap();
    let (fmt_ppr, _) = format_para(
        doc_ppr,
        &idx_ppr,
        &ParaScope::Range(0, 1),
        &ParaFormatSpec {
            auto_space_cjk: Some(true),
            align: Some(wordx_review::AlignKind::Center),
            outline_lvl: Some(Some(1)),
            ..Default::default()
        },
    )
    .unwrap();
    verify_well_formed_xml(&fmt_ppr).unwrap();
    let pp = |tag: &str| fmt_ppr.find(tag).unwrap();
    assert!(pp("<w:topLinePunct ") < pp("<w:autoSpaceDE "));
    assert!(pp("<w:mirrorIndents/>") < pp("<w:suppressOverlap/>"));
    assert!(pp("<w:suppressOverlap/>") < pp(r#"<w:jc w:val="center"/>"#));
    assert!(pp("<w:textboxTightWrap ") < pp("<w:outlineLvl "));

    // 3. format_text, audit_font_table, and replace_font_in_xml ignore <w:rPrChange> and <mc:Fallback>,
    //    and replace_font_in_xml strips overriding w:*Theme attributes.
    let rev_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><w:body><w:p>"#,
        r#"<w:r><w:rPr><w:rFonts w:ascii="Calibri" w:asciiTheme="minorHAnsi" w:hAnsi="Calibri" w:hAnsiTheme="minorHAnsi"/><w:rPrChange w:id="2" w:author="Ed"><w:rPr><w:rFonts w:ascii="Calibri"/></w:rPr></w:rPrChange></w:rPr><w:t>Live</w:t></w:r>"#,
        r#"<mc:AlternateContent><mc:Choice Requires="w14"/><mc:Fallback><w:r><w:rPr><w:rFonts w:ascii="Calibri"/></w:rPr><w:t>Fallback</w:t></w:r></mc:Fallback></mc:AlternateContent>"#,
        r#"</w:p></w:body></w:document>"#,
    );
    let rev_idx = DocumentIndex::parse(rev_doc).unwrap();
    let (txt_out, _) = format_text(
        rev_doc,
        &rev_idx,
        &ParaScope::Range(0, 1),
        &TextFormatSpec {
            color: Some("112233".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    verify_well_formed_xml(&txt_out).unwrap();
    assert!(txt_out.contains(
        r#"<w:rPrChange w:id="2" w:author="Ed"><w:rPr><w:rFonts w:ascii="Calibri"/></w:rPr></w:rPrChange>"#
    ));
    assert!(txt_out.contains(
        r#"<mc:Fallback><w:r><w:rPr><w:rFonts w:ascii="Calibri"/></w:rPr><w:t>Fallback</w:t></w:r></mc:Fallback>"#
    ));
    assert!(txt_out.contains(r#"<w:color w:val="112233"/>"#));

    let hist_only_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><w:body><w:p>"#,
        r#"<w:r><w:rPr><w:rFonts w:ascii="Times New Roman"/><w:rPrChange w:id="2" w:author="Ed"><w:rPr><w:rFonts w:ascii="HistoricCustom"/></w:rPr></w:rPrChange></w:rPr><w:t>Live</w:t></w:r>"#,
        r#"<mc:AlternateContent><mc:Choice Requires="w14"/><mc:Fallback><w:r><w:rPr><w:rFonts w:ascii="FallbackCustom"/></w:rPr><w:t>Fallback</w:t></w:r></mc:Fallback></mc:AlternateContent>"#,
        r#"</w:p></w:body></w:document>"#,
    );
    let ft_audit = audit_font_table(None, None, hist_only_doc, None, &[]).unwrap();
    assert!(!ft_audit.used_fonts.iter().any(|f| f == "HistoricCustom"));
    assert!(!ft_audit.used_fonts.iter().any(|f| f == "FallbackCustom"));

    let (rep_font, rep_report) =
        replace_font_in_xml(rev_doc, "Calibri", "Times New Roman").unwrap();
    verify_well_formed_xml(&rep_font).unwrap();
    assert_eq!(rep_report.replacements, 1);
    assert!(!rep_font.contains("asciiTheme"));
    assert!(!rep_font.contains("hAnsiTheme"));
    assert!(rep_font.contains(
        r#"<w:rPrChange w:id="2" w:author="Ed"><w:rPr><w:rFonts w:ascii="Calibri"/></w:rPr></w:rPrChange>"#
    ));
    assert!(rep_font.contains(
        r#"<mc:Fallback><w:r><w:rPr><w:rFonts w:ascii="Calibri"/></w:rPr><w:t>Fallback</w:t></w:r></mc:Fallback>"#
    ));

    // 4. format_para preserves attributes on self-closing <w:p .../>.
    let sc_doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body><w:p w14:paraId="12345678" w:rsidR="00AA11BB"/></w:body></w:document>"#;
    let sc_idx = DocumentIndex::parse(sc_doc).unwrap();
    let (sc_out, _) = format_para(
        sc_doc,
        &sc_idx,
        &ParaScope::Range(0, 1),
        &ParaFormatSpec {
            align: Some(wordx_review::AlignKind::Center),
            ..Default::default()
        },
    )
    .unwrap();
    verify_well_formed_xml(&sc_out).unwrap();
    assert!(sc_out.contains(r#"w14:paraId="12345678""#));
    assert!(sc_out.contains(r#"w:rsidR="00AA11BB""#));

    // 5. clean_stray_outline_levels validates and returns transformed XML even on dry_run=true.
    let stray_doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:pPr><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>Body sentence ending with period.</w:t></w:r></w:p></w:body></w:document>"#;
    let (dry_clean, dry_rep) = clean_stray_outline_levels(stray_doc, None, true).unwrap();
    assert!(dry_rep.dry_run);
    assert_eq!(dry_rep.cleaned_count, 1);
    assert!(!dry_clean.contains("outlineLvl"));
}

#[test]
fn styles_clear_direct_formatting_catalog_and_self_closing() {
    // 1. clear_direct_formatting: nested <w:r> in <w:ruby>, paired <w:vertAlign>, paired <w:fldChar>,
    //    <w:fldSimple>, <w:object>, and multi-paragraph fld_depth starting before range_start.
    let doc_clear = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:body>"#,
        // p0: opens multi-paragraph complex field
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"><w:fldData/></w:fldChar></w:r><w:r><w:instrText> TOC </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r></w:p>"#,
        // p1: inside multi-paragraph field -> must stay protected when range is 1..3
        r#"<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Field Item</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        // p2: paired vertAlign, fldSimple, object, and ruby nested runs
        r#"<w:p>"#,
        r#"<w:r><w:rPr><w:b/><w:vertAlign w:val="superscript"></w:vertAlign></w:rPr><w:t>2</w:t></w:r>"#,
        r#"<w:fldSimple w:instr=" PAGE "><w:r><w:rPr><w:b/></w:rPr><w:t>1</w:t></w:r></w:fldSimple>"#,
        r#"<w:r><w:rPr><w:b/></w:rPr><w:object/></w:r>"#,
        r#"<w:r><w:rPr><w:b/></w:rPr><w:ruby><w:rt><w:r><w:rPr><w:sz w:val="12"/></w:rPr><w:t>rt</w:t></w:r></w:rt><w:rubyBase><w:r><w:t>base</w:t></w:r></w:rubyBase></w:ruby><w:t>Tail</w:t></w:r>"#,
        r#"</w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let cleared = clear_direct_formatting(doc_clear, 1, 3).unwrap();
    verify_well_formed_xml(&cleared).unwrap();
    assert!(cleared.contains(r#"<w:r><w:rPr><w:b/></w:rPr><w:t>Field Item</w:t></w:r>"#));
    assert!(cleared.contains(r#"<w:rPr><w:vertAlign w:val="superscript"></w:vertAlign></w:rPr>"#));
    assert!(cleared.contains(r#"<w:fldSimple w:instr=" PAGE "><w:r><w:rPr><w:b/></w:rPr><w:t>1</w:t></w:r></w:fldSimple>"#));
    assert!(cleared.contains(r#"<w:r><w:rPr><w:b/></w:rPr><w:object/></w:r>"#));
    assert!(
        cleared.contains(r#"<w:r><w:t>Tail</w:t></w:r>"#)
            || !cleared.contains(r#"<w:r><w:rPr><w:b/></w:rPr><w:ruby>"#)
    );

    // 2. Self-closing <w:styles/> across create_or_update_style, sync_line_number_character_style,
    //    harden_toc_styles, and harden_bibliography_styles.
    let empty_styles = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;
    let doc_simple = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hi</w:t></w:r></w:p></w:body></w:document>"#;
    let created_st = create_or_update_style(
        empty_styles,
        &StyleSpec {
            style_id: "Body".to_string(),
            style_type: "paragraph".to_string(),
            ..Default::default()
        },
    )
    .unwrap();
    verify_well_formed_xml(&created_st).unwrap();
    let ln_st = sync_line_number_character_style(
        empty_styles,
        &LineNumberStyleSpec {
            font: Some("Times New Roman".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    verify_well_formed_xml(&ln_st).unwrap();
    let (toc_st, _) =
        harden_toc_styles(doc_simple, empty_styles, &HardenTocStylesOptions::default()).unwrap();
    verify_well_formed_xml(&toc_st).unwrap();
    let (bib_st, _) =
        harden_bibliography_styles(empty_styles, &HardenBibliographyStyleOptions::default())
            .unwrap();
    verify_well_formed_xml(&bib_st).unwrap();

    // 3. merge_rfonts_tag strips theme attrs on LineNumber.
    let ln_theme = concat!(
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="character" w:styleId="LineNumber"><w:rPr><w:rFonts w:asciiTheme="minorHAnsi" w:eastAsiaTheme="minorEastAsia"/></w:rPr></w:style>"#,
        r#"</w:styles>"#,
    );
    let ln_fixed = sync_line_number_character_style(
        ln_theme,
        &LineNumberStyleSpec {
            font: Some("Times New Roman".to_string()),
            east_asia: Some("SimSun".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!ln_fixed.contains("asciiTheme"));
    assert!(!ln_fixed.contains("eastAsiaTheme"));

    // 4. import_styles_xml no-op returns exact target XML and handles spaced xmlns + entity attrs.
    let target_noop = r#"<w:styles xmlns:w = "http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="A &amp; B"/></w:style></w:styles>"#;
    let ref_xml = r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style></w:styles>"#;
    let (noop_out, noop_rep) = import_styles_xml(
        Some(target_noop),
        ref_xml,
        &StyleImportOptions {
            style_ids: vec!["Normal".to_string()],
            overwrite: false,
        },
    )
    .unwrap();
    assert!(noop_rep.imported_styles.is_empty());
    assert!(noop_rep.overwritten_styles.is_empty());
    assert_eq!(noop_out, target_noop);

    // 5. dry_run=true returns updated XML for harden_toc_styles, harden_bibliography_styles,
    //    and harden_bibliography_paragraphs_with_opts.
    let (dry_toc, dry_toc_rep) = harden_toc_styles(
        doc_simple,
        empty_styles,
        &HardenTocStylesOptions {
            dry_run: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(dry_toc_rep.dry_run);
    assert_ne!(dry_toc, empty_styles);
    verify_well_formed_xml(&dry_toc).unwrap();

    let (dry_bib, dry_bib_rep) = harden_bibliography_styles(
        empty_styles,
        &HardenBibliographyStyleOptions {
            dry_run: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(dry_bib_rep.dry_run);
    assert_ne!(dry_bib, empty_styles);
    verify_well_formed_xml(&dry_bib).unwrap();

    // 6. next_sdt_id avoids colliding with existing SDT ID.
    let doc_with_sdt = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Intro</w:t></w:r></w:p><w:sdt><w:sdtPr><w:id w:val="1000002"/></w:sdtPr><w:sdtContent><w:p><w:r><w:t>Old</w:t></w:r></w:p></w:sdtContent></w:sdt></w:body></w:document>"#;
    let with_new_sdt = insert_toc_field_with_opts(
        doc_with_sdt,
        &ParaSelector::Index(0),
        TocKind::Toc,
        None,
        &TocInsertOptions {
            wrap_sdt: true,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(with_new_sdt.matches(r#"w:val="1000002""#).count(), 1);

    // 7. Validation of size_pt and line_spacing on StyleSpec & HardenBibliographyStyleOptions.
    assert!(
        create_or_update_style(
            empty_styles,
            &StyleSpec {
                style_id: "BadSz".to_string(),
                style_type: "paragraph".to_string(),
                size_pt: Some(0.0),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(
        create_or_update_style(
            empty_styles,
            &StyleSpec {
                style_id: "BadLs".to_string(),
                style_type: "paragraph".to_string(),
                line_spacing: Some(LineSpacingSpec::Multiple(0.0)),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(
        harden_bibliography_styles(
            empty_styles,
            &HardenBibliographyStyleOptions {
                line_spacing: Some(LineSpacingSpec::ExactPt(-1.0)),
                ..Default::default()
            }
        )
        .is_err()
    );

    // 8. patch_para_runs_font_size skips <w:moveFrom> and handles <w:ruby>.
    let bib_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr>"#,
        r#"<w:moveFrom w:id="1" w:author="Ed"><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>Moved</w:t></w:r></w:moveFrom>"#,
        r#"<w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:ruby><w:rt><w:r><w:rPr><w:sz w:val="10"/></w:rPr><w:t>rt</w:t></w:r></w:rt><w:rubyBase><w:r><w:t>base</w:t></w:r></w:rubyBase></w:ruby><w:t>Ref</w:t></w:r>"#,
        r#"</w:p></w:body></w:document>"#,
    );
    let (bib_out, _) = harden_bibliography_paragraphs_with_opts(
        bib_doc,
        &BibParaHardeningOptions {
            font_size_half_pt: Some(15),
            ..Default::default()
        },
    )
    .unwrap();
    verify_well_formed_xml(&bib_out).unwrap();
    assert!(bib_out.contains(r#"<w:moveFrom w:id="1" w:author="Ed"><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>Moved</w:t></w:r></w:moveFrom>"#));
    assert!(
        bib_out
            .contains(r#"<w:rt><w:r><w:rPr><w:sz w:val="10"/></w:rPr><w:t>rt</w:t></w:r></w:rt>"#)
    );
    assert!(bib_out.contains(r#"<w:sz w:val="15"/><w:szCs w:val="15"/></w:rPr><w:ruby>"#));
}

#[test]
fn numbering_ppr_change_mac_cleanup_and_self_closing() {
    let ct_empty = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#;
    let rels_empty = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"/>"#;
    let (ct_out, ct_changed) = ensure_numbering_in_content_types(ct_empty).unwrap();
    assert!(ct_changed);
    verify_well_formed_xml(&ct_out).unwrap();
    let (rels_out, rels_changed) = ensure_numbering_in_rels(rels_empty).unwrap();
    assert!(rels_changed);
    verify_well_formed_xml(&rels_out).unwrap();

    // <w:num> and <w:abstractNum> must precede <w:numIdMacAtCleanup/>.
    let doc_plain = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Anchor</w:t></w:r></w:p></w:body></w:document>"#;
    let nxml_mac = concat!(
        r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:abstractNum w:abstractNumId="0"><w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/></w:lvl></w:abstractNum>"#,
        r#"<w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>"#,
        r#"<w:numIdMacAtCleanup w:val="1"/>"#,
        r#"</w:numbering>"#,
    );
    let added = add_list_items_with_opts(
        doc_plain,
        Some(nxml_mac),
        ct_out.as_str(),
        rels_out.as_str(),
        Some(&ParaSelector::Index(0)),
        &[wordx_review::ListItemInput {
            text: "Item".to_string(),
            level: 0,
        }],
        wordx_review::ListKind::Decimal,
        &AddListOptions::default(),
    )
    .unwrap();
    verify_well_formed_xml(&added.updated_numbering_xml).unwrap();
    assert!(
        added.updated_numbering_xml.rfind("</w:num>").unwrap()
            < added
                .updated_numbering_xml
                .find("<w:numIdMacAtCleanup")
                .unwrap()
    );

    // <w:pPrChange> inside <w:pPr> must not leak old numId or corrupt restart_list_range.
    let doc_ppr_rev = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:pPrChange w:id="1" w:author="Ed"><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="99"/></w:numPr></w:pPr></w:pPrChange><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>Item 1</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pPrChange w:id="2" w:author="Ed"><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="99"/></w:numPr></w:pPr></w:pPrChange></w:pPr><w:r><w:t>Unnumbered</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let listed = list_numbered_paragraphs(doc_ppr_rev, Some(nxml_mac)).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].para_idx, 0);
    assert_eq!(listed[0].num_id, 1);

    let restarted = restart_list_range(doc_ppr_rev, nxml_mac, 0, 1, 5).unwrap();
    verify_well_formed_xml(&restarted.updated_doc_xml).unwrap();
    assert_eq!(restarted.paragraphs_updated, 1);
    assert!(restarted.updated_doc_xml.contains(
        r#"<w:pPrChange w:id="1" w:author="Ed"><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="99"/></w:numPr></w:pPr></w:pPrChange>"#
    ));
}

#[test]
fn lint_change_depths_rpr_nesting_paired_outline_and_mojibake() {
    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:body>"#,
        // p0: paired outlineLvl="1" on body prose + nested rPr inside rPrChange
        r#"<w:p><w:pPr><w:outlineLvl w:val="1"></w:outlineLvl><w:pPrChange w:id="1" w:author="Ed"><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:pPrChange></w:pPr>"#,
        r#"<w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="SimSun"/><w:rPrChange w:id="2" w:author="Ed"><w:rPr><w:rFonts w:ascii="Calibri" w:eastAsia="瀹嬩綋"/><w:caps/></w:rPr></w:rPrChange><w:sz w:val="24"/></w:rPr><w:t>Body sentence with 10 kg.</w:t></w:r></w:p>"#,
        // sectPr: active line numbering + sectPrChange that must not reset/inject docGrid
        r#"<w:sectPr><w:lnNumType w:countBy="1"/><w:sectPrChange w:id="3" w:author="Ed"><w:sectPr><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr></w:sectPrChange></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let issues = lint_document_with_styles(doc, None, &idx, LintProfile::Academic);
    assert!(
        issues
            .iter()
            .any(|i| i.code == "FMT_STRAY_OUTLINE_LVL" && i.para_idx == Some(0))
    );
    assert!(!issues.iter().any(|i| i.code == "FONT_PLATFORM_DRIFT"));
    assert!(!issues.iter().any(|i| i.code == "FMT_HIDDEN_ALL_CAPS"));
    assert!(!issues.iter().any(|i| i.code == "FONT_MOJIBAKE"));

    let moj_issues = lint_mojibake_rfonts_in_xml("word/document.xml", doc, true);
    assert!(moj_issues.is_empty());

    // Paired <w:outlineLvl w:val="0"></w:outlineLvl> triggers PAG001 when keepNext is absent.
    let doc_h = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:pPr><w:outlineLvl w:val="0"></w:outlineLvl></w:pPr><w:r><w:t>Heading</w:t></w:r></w:p></w:body></w:document>"#;
    let idx_h = DocumentIndex::parse(doc_h).unwrap();
    let issues_h = lint_document_with_styles(doc_h, None, &idx_h, LintProfile::Academic);
    assert!(
        issues_h
            .iter()
            .any(|i| i.code == "PAG001" && i.para_idx == Some(0))
    );
}

#[test]
fn stats_and_scope_outline_demotion_txbx_ppr_change_and_implicit_normal() {
    let styles = concat!(
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="paragraph" w:default="1" w:styleId="a"><w:name w:val="Normal"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
        // Explicitly demoted heading style via outlineLvl="9"
        r#"<w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/><w:pPr><w:outlineLvl w:val="9"/></w:pPr></w:style>"#,
        r#"</w:styles>"#,
    );
    let levels = parse_styles_heading_levels(styles);
    assert_eq!(levels.get("Heading1").copied(), Some(1));
    assert!(!levels.contains_key("Heading2"));

    let doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>"#,
        // p0: real Heading1
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>1. Intro</w:t></w:r></w:p>"#,
        // p1: implicit Normal (no <w:pStyle>) with <w:pPrChange> old outlineLvl + textbox child + fallback
        r#"<w:p><w:pPr><w:pPrChange w:id="1" w:author="Ed"><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:pPrChange></w:pPr>"#,
        r#"<w:r><w:t>Body with textbox</w:t></w:r>"#,
        r#"<w:drawing><wps:txbx><w:txbxContent><w:p><w:pPr><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>Box</w:t></w:r></w:p></w:txbxContent></wps:txbx></w:drawing>"#,
        r#"<mc:AlternateContent><mc:Choice Requires="w14"/><mc:Fallback><w:pPr><w:outlineLvl w:val="0"/></w:pPr></mc:Fallback></mc:AlternateContent>"#,
        r#"</w:p>"#,
        // p3: Heading1 inline demoted with outlineLvl="9"
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:outlineLvl w:val="9"/></w:pPr><w:r><w:t>Demoted inline</w:t></w:r></w:p>"#,
        // p4: Heading2 demoted in styles.xml
        r#"<w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>Demoted style</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc).unwrap();
    let spans = resolve_document_section_spans(doc, Some(styles), &idx);
    // Only p0 ("1. Intro") and p2 ("Box" inside txbx) have authentic heading levels; p1, p3, p4 are NOT headings!
    let titles: Vec<&str> = spans.iter().map(|s| s.title.as_str()).collect();
    assert!(!titles.contains(&"Body with textbox"));
    assert!(!titles.contains(&"Demoted inline"));
    assert!(!titles.contains(&"Demoted style"));

    let stats_rep = compute_document_stats(
        doc,
        Some(styles),
        None,
        None,
        &StatsOptions {
            by_section: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        !stats_rep
            .sections
            .iter()
            .any(|s| s.heading == "Demoted inline")
    );
    assert!(
        !stats_rep
            .sections
            .iter()
            .any(|s| s.heading == "Demoted style")
    );

    // ScopeQuery normalizes implicit Normal / 正文 style
    let normal_scope = ScopeQuery {
        style: Some("正文".to_string()),
        ..Default::default()
    };
    let normal_paras = normal_scope.resolve(doc, Some(styles), &idx).unwrap();
    assert!(normal_paras.contains(&1));

    // ScopeQuery headings_only must NOT treat demoted Heading1/Heading2 as headings
    let headings_scope = ScopeQuery {
        headings_only: true,
        ..Default::default()
    };
    let heading_paras = headings_scope.resolve(doc, Some(styles), &idx).unwrap();
    assert!(!heading_paras.contains(&1));
    assert!(!heading_paras.contains(&3));
    assert!(!heading_paras.contains(&4));

    // ScopeQuery contains remains exact case-sensitive
    let contains_lower = ScopeQuery {
        contains: Some("body with".to_string()),
        ..Default::default()
    };
    assert!(
        contains_lower
            .resolve(doc, Some(styles), &idx)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn meta_pretty_custom_entities_prefixes_minimal_core_and_self_closing() {
    // 1. Pretty-printed custom.xml + entity-encoded property name
    let pretty_custom = concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        "<Properties xmlns=\"http://schemas.openxmlformats.org/officeDocument/2006/custom-properties\" xmlns:vt=\"http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes\">\n",
        "  <property fmtid=\"{D5CDD505-2E9C-101B-9397-08002B2CF9AE}\" pid=\"2\" name=\"A &amp; B\">\n",
        "    <vt:lpwstr>Val 1</vt:lpwstr>\n",
        "  </property>\n",
        "</Properties>\n",
    );
    let (parsed_custom, _) = parse_custom_properties(pretty_custom).unwrap();
    assert_eq!(
        parsed_custom.get("A & B").map(String::as_str),
        Some("Val 1")
    );

    // 2. Minimal core.xml missing xmlns:dc, non-cp/dc prefix, self-closing roots
    let minimal_core = r#"<?xml version="1.0" encoding="UTF-8"?><coreProperties xmlns="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"/>"#;
    let empty_app = r#"<?xml version="1.0" encoding="UTF-8"?><ep:Properties xmlns:ep="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"/>"#;
    let ct_self = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#;
    let rels_self = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"/>"#;

    let (ct_st, ct_ch) = ensure_styles_in_content_types(ct_self).unwrap();
    assert!(ct_ch);
    verify_well_formed_xml(&ct_st).unwrap();
    let (rels_st, rels_ch) = ensure_styles_in_rels(rels_self).unwrap();
    assert!(rels_ch);
    verify_well_formed_xml(&rels_st).unwrap();

    let res = apply_meta_set(
        Some(minimal_core),
        Some(empty_app),
        Some(pretty_custom),
        Some(rels_self),
        Some(ct_self),
        &MetaSetSpec {
            title: Some("New Title".to_string()),
            keywords: Some("k1, k2".to_string()),
            company: Some("Lab".to_string()),
            custom: vec![("A & B".to_string(), "Val 2".to_string())],
            ..Default::default()
        },
    )
    .unwrap();

    let core_out = res.updated_core_xml.as_deref().unwrap();
    let app_out = res.updated_app_xml.as_deref().unwrap();
    let custom_out = res.updated_custom_xml.as_deref().unwrap();
    verify_well_formed_xml(core_out).unwrap();
    verify_well_formed_xml(app_out).unwrap();
    verify_well_formed_xml(custom_out).unwrap();
    assert!(core_out.contains("http://purl.org/dc/elements/1.1/"));
    assert!(app_out.contains("<ep:Company>Lab</ep:Company>"));

    let full = inspect_full_metadata(Some(core_out), Some(app_out), Some(custom_out)).unwrap();
    assert_eq!(full.core_app.title.as_deref(), Some("New Title"));
    assert_eq!(full.core_app.keywords.as_deref(), Some("k1, k2"));
    assert_eq!(full.core_app.company.as_deref(), Some("Lab"));
    assert_eq!(full.custom.get("A & B").map(String::as_str), Some("Val 2"));
}

#[test]
fn harden_toc_styles_levels_and_runtime_catalog() {
    let doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p></w:body></w:document>"#;
    let empty_styles = r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style></w:styles>"#;

    // 1. levels: Some((1, 5)) creates TOC1..TOC5 with expected indentations.
    let (out_1_5, rep_1_5) = harden_toc_styles(
        doc,
        empty_styles,
        &HardenTocStylesOptions {
            levels: Some((1, 5)),
            include_table_of_figures: false,
            ..Default::default()
        },
    )
    .unwrap();
    verify_well_formed_xml(&out_1_5).unwrap();
    assert_eq!(
        rep_1_5.created_styles,
        vec!["TOC1", "TOC2", "TOC3", "TOC4", "TOC5"]
    );
    assert!(out_1_5.contains(r#"w:styleId="TOC4""#));
    assert!(out_1_5.contains(r#"w:left="720""#));
    assert!(out_1_5.contains(r#"w:styleId="TOC5""#));
    assert!(out_1_5.contains(r#"w:left="960""#));

    // 2. levels: Some((1, 1)) touches only TOC1 + TableofFigures.
    let (out_1_1, rep_1_1) = harden_toc_styles(
        doc,
        empty_styles,
        &HardenTocStylesOptions {
            levels: Some((1, 1)),
            include_table_of_figures: true,
            ..Default::default()
        },
    )
    .unwrap();
    verify_well_formed_xml(&out_1_1).unwrap();
    assert_eq!(rep_1_1.created_styles, vec!["TOC1", "TableofFigures"]);
    assert!(!out_1_1.contains(r#"w:styleId="TOC2""#));

    // 3. Invalid level bounds return Err.
    for bad in [(4, 2), (0, 3), (1, 10)] {
        assert!(
            harden_toc_styles(
                doc,
                empty_styles,
                &HardenTocStylesOptions {
                    levels: Some(bad),
                    ..Default::default()
                },
            )
            .is_err()
        );
    }

    // 4. StylesRuntimeCatalog: Event::Empty <w:style/>, ilvl inheritance, outlineLvl="9" demotion.
    let styles_cat_xml = concat!(
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="paragraph" w:default="1" w:styleId="EmptyDefault"/>"#,
        r#"<w:style w:type="paragraph" w:styleId="ParentNum"><w:pPr><w:numPr><w:ilvl w:val="2"/><w:numId w:val="5"/></w:numPr></w:pPr></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="ChildNum"><w:basedOn w:val="ParentNum"/><w:pPr><w:numPr><w:numId w:val="7"/></w:numPr></w:pPr></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="9"/></w:pPr></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="SubDemoted"><w:basedOn w:val="Heading1"/></w:style>"#,
        r#"</w:styles>"#,
    );
    let cat = wordx_review::styles::parse_styles_runtime_catalog(styles_cat_xml).unwrap();
    assert_eq!(
        cat.default_paragraph_style_id.as_deref(),
        Some("EmptyDefault")
    );
    let resolved_child = cat.resolve("ChildNum");
    assert_eq!(resolved_child.num_id, Some(7));
    assert_eq!(resolved_child.ilvl, Some(2));
    assert!(!cat.is_heading_style("Heading1"));
    assert!(!cat.is_heading_style("SubDemoted"));

    // ScopeQuery with styles_xml=None normalizes Normal / 正文 for unstyled paragraphs.
    let idx = DocumentIndex::parse(doc).unwrap();
    let res_none = ScopeQuery {
        style: Some("正文".to_string()),
        ..Default::default()
    }
    .resolve(doc, None, &idx)
    .unwrap();
    assert_eq!(res_none, vec![0]);
}

#[test]
fn numbering_sync_heading_fonts_ppr_change_and_paired_outline() {
    let numbering_xml = concat!(
        r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:abstractNum w:abstractNumId="10">"#,
        r#"<w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/><w:rPr><w:rFonts w:ascii="Calibri"/></w:rPr></w:lvl>"#,
        r#"</w:abstractNum>"#,
        r#"<w:abstractNum w:abstractNumId="99">"#,
        r#"<w:lvl w:ilvl="2"><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/><w:rPr><w:rFonts w:ascii="Courier New"/></w:rPr></w:lvl>"#,
        r#"</w:abstractNum>"#,
        r#"<w:num w:numId="10"><w:abstractNumId w:val="10"/></w:num>"#,
        r#"<w:num w:numId="99"><w:abstractNumId w:val="99"/></w:num>"#,
        r#"</w:numbering>"#,
    );
    let doc_xml = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr>"#,
        r#"<w:pPrChange w:id="1" w:author="Ed"><w:pPr><w:numPr><w:ilvl w:val="2"/><w:numId w:val="99"/></w:numPr><w:outlineLvl w:val="2"/></w:pPr></w:pPrChange>"#,
        r#"<w:numPr><w:ilvl w:val="0"/><w:numId w:val="10"/></w:numPr>"#,
        r#"<w:outlineLvl w:val="0"></w:outlineLvl>"#,
        r#"</w:pPr><w:r><w:t>1. Title</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );

    let (updated_nxml, rep) = wordx_review::numbering::sync_heading_numbering_fonts(
        doc_xml,
        numbering_xml,
        None,
        &[0],
        None,
        &TextFormatSpec {
            font: Some("Times New Roman".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    verify_well_formed_xml(&updated_nxml).unwrap();
    assert_eq!(rep.levels_updated, 1);
    assert!(updated_nxml.contains(r#"w:ascii="Times New Roman""#));
    assert!(updated_nxml.contains(r#"w:ascii="Courier New""#));
}

#[test]
fn tracked_format_text_para_page_preset_roundtrip_and_non_nesting() {
    let track = FormatTrackOptions {
        author: "Reviewer".to_string(),
        date_iso: Some("2026-05-01T12:00:00Z".to_string()),
    };
    let list_revs = |xml: &str| {
        let i = DocumentIndex::parse(xml).unwrap();
        list_revisions(xml, &i)
    };
    let accept_with = |xml: &str, filter: &RevisionFilter| {
        let i = DocumentIndex::parse(xml).unwrap();
        accept_revisions(xml, &i, filter).unwrap()
    };
    let reject_with = |xml: &str, filter: &RevisionFilter| {
        let i = DocumentIndex::parse(xml).unwrap();
        reject_revisions(xml, &i, filter, filter.is_empty()).unwrap()
    };

    // 1. format_text_with_track: emits w:rPrChange, preserves guards, skips no-ops, never nests,
    //    and round-trips with list_revisions / accept_revisions / reject_revisions.
    let text_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
        r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" "#,
        r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><w:body><w:p>"#,
        r#"<w:r><w:rPr><w:b/><w:color w:val="0000FF"/></w:rPr><w:t>Live</w:t></w:r>"#,
        r#"<w:del w:id="5" w:author="Old"><w:r><w:delText>Deleted</w:delText></w:r></w:del>"#,
        r#"<m:oMath><m:r><w:rPr><w:b/></w:rPr><m:t>x</m:t></m:r></m:oMath>"#,
        r#"<mc:AlternateContent><mc:Choice Requires="w14"/><mc:Fallback><w:r><w:t>Fallback</w:t></w:r></mc:Fallback></mc:AlternateContent>"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> PAGE </w:instrText></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        r#"</w:p></w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(text_doc).unwrap();
    let spec1 = TextFormatSpec {
        color: Some("FF0000".to_string()),
        ..Default::default()
    };
    let all_scope = ParaScope::All {
        include_tables: false,
    };
    let (tracked1, rep1) =
        format_text_with_track(text_doc, &idx, &all_scope, &spec1, Some(&track)).unwrap();
    verify_well_formed_xml(&tracked1).unwrap();
    assert_eq!(rep1.items_updated, 1);
    assert!(tracked1.contains(r#"<w:color w:val="FF0000"/>"#));
    assert!(tracked1.contains(r#"<w:rPrChange w:id="6" w:author="Reviewer" w:date="2026-05-01T12:00:00Z"><w:rPr><w:b/><w:color w:val="0000FF"/></w:rPr></w:rPrChange>"#));
    // Guards untouched
    assert!(tracked1.contains(
        r#"<w:del w:id="5" w:author="Old"><w:r><w:delText>Deleted</w:delText></w:r></w:del>"#
    ));
    assert!(
        tracked1.contains(r#"<m:oMath><m:r><w:rPr><w:b/></w:rPr><m:t>x</m:t></m:r></m:oMath>"#)
    );
    assert!(tracked1.contains(r#"<mc:Fallback><w:r><w:t>Fallback</w:t></w:r></mc:Fallback>"#));
    assert!(tracked1.contains(r#"<w:r><w:instrText> PAGE </w:instrText></w:r>"#));

    // Re-applying the exact same spec is a no-op (no new revision emitted).
    let idx1 = DocumentIndex::parse(&tracked1).unwrap();
    let (noop_out, noop_rep) =
        format_text_with_track(&tracked1, &idx1, &all_scope, &spec1, Some(&track)).unwrap();
    assert_eq!(noop_rep.items_updated, 0);
    assert_eq!(noop_out, tracked1);

    // Re-formatting with a new color replaces w:rPrChange cleanly without nesting.
    let spec2 = TextFormatSpec {
        color: Some("00AA00".to_string()),
        ..Default::default()
    };
    let (tracked2, rep2) =
        format_text_with_track(&tracked1, &idx1, &all_scope, &spec2, Some(&track)).unwrap();
    verify_well_formed_xml(&tracked2).unwrap();
    assert_eq!(rep2.items_updated, 1);
    assert_eq!(tracked2.matches("<w:rPrChange ").count(), 1);
    assert!(tracked2.contains(r#"<w:rPrChange w:id="7""#));

    // Review list / accept / reject round-trip on tracked1.
    let revs = list_revs(&tracked1);
    assert!(revs.iter().any(|r| r.id == "6" && r.author == "Reviewer"));
    let (accepted, _) = accept_with(
        &tracked1,
        &RevisionFilter {
            ids: vec!["6".to_string()],
            author: None,
        },
    );
    verify_well_formed_xml(&accepted).unwrap();
    assert!(!accepted.contains("<w:rPrChange"));
    assert!(accepted.contains(r#"<w:color w:val="FF0000"/>"#));

    let (rejected, _) = reject_with(
        &tracked1,
        &RevisionFilter {
            ids: vec!["6".to_string()],
            author: None,
        },
    );
    verify_well_formed_xml(&rejected).unwrap();
    assert!(!rejected.contains("<w:rPrChange"));
    assert!(rejected.contains(r#"<w:color w:val="0000FF"/>"#));
    assert!(!rejected.contains(r#"<w:color w:val="FF0000"/>"#));

    // 2. format_para_with_clear_tabs_tracked: canonical order (after w:rPr and w:sectPr),
    //    excludes w:rPr / w:sectPr from snapshot, round-trips accept/reject.
    let para_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:pPr><w:jc w:val="left"/><w:rPr><w:b/></w:rPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr><w:r><w:t>Hello</w:t></w:r></w:p>"#,
        r#"</w:body></w:document>"#,
    );
    let pidx = DocumentIndex::parse(para_doc).unwrap();
    let pspec = ParaFormatSpec {
        align: Some(AlignKind::Center),
        ..Default::default()
    };
    let (ptracked, prep) = format_para_with_clear_tabs_tracked(
        para_doc,
        &pidx,
        &all_scope,
        &pspec,
        false,
        Some(&track),
    )
    .unwrap();
    verify_well_formed_xml(&ptracked).unwrap();
    assert_eq!(prep.items_updated, 1);
    assert!(ptracked.find("</w:sectPr>").unwrap() < ptracked.find("<w:pPrChange ").unwrap());
    let ppr_change_slice = &ptracked[ptracked.find("<w:pPrChange ").unwrap()..];
    assert!(ppr_change_slice.contains(r#"<w:jc w:val="left"/>"#));
    assert!(!ppr_change_slice.contains("<w:rPr>"));
    assert!(!ppr_change_slice.contains("<w:sectPr>"));
    let (prejected, _) = reject_with(&ptracked, &RevisionFilter::default());
    verify_well_formed_xml(&prejected).unwrap();
    assert!(!prejected.contains("<w:pPrChange"));
    assert!(prejected.contains(r#"<w:jc w:val="left"/>"#));
    assert!(prejected.contains("<w:rPr><w:b/></w:rPr>"));
    assert!(prejected.contains("<w:sectPr>"));

    // 3. format_page_with_track & update_section_layout_with_track: w:sectPrChange last child,
    //    no-op skip, accept/reject round-trip.
    let page_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:t>Sec0</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let page_spec = PageLayoutSpec {
        paper: Some(PaperKind::A4),
        ..Default::default()
    };
    let (page_tracked, page_rep) =
        update_section_layout_with_track(page_doc, Some(0), &page_spec, Some(&track)).unwrap();
    verify_well_formed_xml(&page_tracked).unwrap();
    assert_eq!(page_rep.items_updated, 1);
    assert!(page_tracked.contains("<w:sectPrChange "));
    assert!(
        page_tracked.find("<w:pgMar ").unwrap() < page_tracked.find("<w:sectPrChange ").unwrap()
    );
    assert!(page_tracked.contains(r#"<w:pgSz w:w="11906" w:h="16838"/>"#));
    // No-op re-apply
    let (page_noop, page_noop_rep) =
        format_page_with_track(&page_tracked, &page_spec, Some(&track)).unwrap();
    assert_eq!(page_noop_rep.items_updated, 0);
    assert_eq!(page_noop, page_tracked);
    // Reject restores Letter paper size
    let (page_rej, _) = reject_with(&page_tracked, &RevisionFilter::default());
    verify_well_formed_xml(&page_rej).unwrap();
    assert!(!page_rej.contains("<w:sectPrChange"));
    assert!(page_rej.contains(r#"w:w="12240""#));

    // 4. format_preset_with_track: emits unique IDs across rPrChange, pPrChange, sectPrChange.
    let preset = FormatPreset::parse("nature-manuscript").unwrap();
    let (preset_tracked, preset_rep) =
        format_preset_with_track(page_doc, preset, Some(&track)).unwrap();
    verify_well_formed_xml(&preset_tracked).unwrap();
    assert!(preset_rep.items_updated >= 3);
    assert!(preset_tracked.contains("<w:rPrChange "));
    assert!(preset_tracked.contains("<w:pPrChange "));
    assert!(preset_tracked.contains("<w:sectPrChange "));
    let preset_revs = list_revs(&preset_tracked);
    let unique_ids: std::collections::HashSet<&str> =
        preset_revs.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        unique_ids.len(),
        preset_revs.len(),
        "preset revision IDs must be strictly unique"
    );
    let (preset_acc, _) = accept_with(&preset_tracked, &RevisionFilter::default());
    verify_well_formed_xml(&preset_acc).unwrap();
    assert!(list_revs(&preset_acc).is_empty());
}

#[test]
fn tracked_table_style_and_props_roundtrip_and_noop() {
    let track = FormatTrackOptions {
        author: "TableEd".to_string(),
        date_iso: Some("2026-05-01T12:00:00Z".to_string()),
    };
    let list_revs = |xml: &str| {
        let i = DocumentIndex::parse(xml).unwrap();
        list_revisions(xml, &i)
    };
    let accept_all = |xml: &str| {
        let i = DocumentIndex::parse(xml).unwrap();
        accept_revisions(xml, &i, &RevisionFilter::default()).unwrap()
    };
    let reject_all = |xml: &str| {
        let i = DocumentIndex::parse(xml).unwrap();
        reject_revisions(xml, &i, &RevisionFilter::default(), true).unwrap()
    };
    let tbl_doc = concat!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:tbl><w:tblPr><w:tblW w:w="5000" w:type="pct"/></w:tblPr>"#,
        r#"<w:tr><w:tc><w:p><w:r><w:t>H1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>H2</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"<w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"</w:tbl></w:body></w:document>"#,
    );

    let (styled, srep) =
        table_style_preset_with_track(tbl_doc, 0, TablePreset::ThreeLine, true, true, Some(&track))
            .unwrap();
    verify_well_formed_xml(&styled).unwrap();
    assert!(srep.track_changes);
    assert!(styled.contains("<w:tblPrChange "));
    assert!(styled.contains("<w:trPrChange "));
    assert!(styled.contains("<w:tcPrChange "));
    // Canonical ordering: *PrChange is last child before closing tag.
    assert!(styled.contains("</w:tblPrChange></w:tblPr>"));
    assert!(styled.contains("</w:trPrChange></w:trPr>"));
    assert!(styled.contains("</w:tcPrChange></w:tcPr>"));

    // No-op re-apply emits no new revisions.
    let (styled_noop, noop_rep) =
        table_style_preset_with_track(&styled, 0, TablePreset::ThreeLine, true, true, Some(&track))
            .unwrap();
    assert!(!noop_rep.track_changes);
    assert_eq!(styled_noop, styled);

    // table_set_props_with_track with h_align emits w:tcPrChange + cell w:pPrChange, without nesting.
    let props_spec = TablePropsSpec {
        rows: Some(vec![0]),
        shading: Some(Some("F2F2F2".to_string())),
        h_align: Some(TableHAlign::Center),
        ..Default::default()
    };
    let (propped, prep) =
        table_set_props_with_track(&styled, 0, &props_spec, Some(&track)).unwrap();
    verify_well_formed_xml(&propped).unwrap();
    assert!(prep.track_changes);
    assert!(propped.contains(r#"<w:shd w:val="clear" w:color="auto" w:fill="F2F2F2"/>"#));
    assert!(propped.contains("<w:pPrChange "));

    // Round-trip list / accept / reject.
    let revs = list_revs(&propped);
    assert!(!revs.is_empty());
    let unique_ids: std::collections::HashSet<&str> = revs.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(unique_ids.len(), revs.len());

    let (accepted, _) = accept_all(&propped);
    verify_well_formed_xml(&accepted).unwrap();
    assert!(list_revs(&accepted).is_empty());
    assert!(accepted.contains(r#"w:fill="F2F2F2""#));

    let (rejected, _) = reject_all(&styled);
    verify_well_formed_xml(&rejected).unwrap();
    assert!(list_revs(&rejected).is_empty());
    assert!(!rejected.contains("<w:tblBorders>"));
}
