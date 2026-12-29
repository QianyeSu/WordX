use serde_json::{Value, json};
use wordx_cite::{
    AuthorCase, BibEntry, CitationItemSpec, CiteMergeOptions, CiteRemoveOptions, PreviewCiteStyle,
    ResolvedCitationItem, SyncPreviewOptions, ZoteroLiveBuilder,
    detect_zotero_track_changes_hazards, merge_zotero_citation_fields_in_parts,
    mutate_zotero_citation_items_with_opts, remove_zotero_citation_fields,
    sync_zotero_citation_previews_in_parts_with_options,
    sync_zotero_citation_previews_in_parts_with_opts, validate_citations,
};
use wordx_span::{DocumentIndex, RunBuilder, RunStyle, verify_well_formed_xml};

fn sample_entry(key: &str, authors: &[(&str, &str)], year: &str) -> BibEntry {
    let author_json: Vec<Value> = authors
        .iter()
        .map(|(f, g)| {
            if g.is_empty() {
                json!({ "family": f })
            } else {
                json!({ "family": f, "given": g })
            }
        })
        .collect();
    BibEntry {
        key: key.to_string(),
        uri: format!("http://zotero.org/users/999/items/{key}"),
        title: format!("Title {key}"),
        first_author: authors
            .first()
            .map(|a| a.0)
            .unwrap_or("Unknown")
            .to_string(),
        year: year.to_string(),
        csl_json: json!({
            "id": key,
            "type": "article-journal",
            "title": format!("Title {key}"),
            "author": author_json,
            "container-title": "Journal of Testing",
            "issued": { "date-parts": [[year.parse::<i64>().unwrap_or(2024)]] }
        }),
    }
}

fn wrap_doc(body: &str) -> String {
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
            r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
            r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
            r#"xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" "#,
            r#"xmlns:v="urn:schemas-microsoft-com:vml" "#,
            r#"mc:Ignorable="wps">"#,
            r#"<w:body>{body}</w:body></w:document>"#,
        ),
        body = body,
    )
}

#[test]
fn remove_track_spares_ppr_trpr_pprchange_and_unrelated_ins_markers() {
    let e1 = sample_entry("K1", &[("Smith", "")], "2024");
    let f1 = ZoteroLiveBuilder::build_field_xml("cidRm1", &[e1], "[1]", true).unwrap();

    let body = format!(
        concat!(
            // Para 0: unrelated paragraph with live <w:pPr><w:rPr><w:ins .../></w:rPr></w:pPr>,
            // <w:pPrChange> snapshot <w:ins .../>, and an unrelated empty <w:ins/> in content.
            r#"<w:p><w:pPr><w:rPr><w:ins w:id="1" w:author="Other" w:date="2026-01-01T00:00:00Z"/></w:rPr>"#,
            r#"<w:pPrChange w:id="2" w:author="Other" w:date="2026-01-01T00:00:00Z"><w:pPr><w:rPr><w:ins w:id="3" w:author="Other" w:date="2026-01-01T00:00:00Z"/></w:rPr></w:pPr></w:pPrChange></w:pPr>"#,
            r#"<w:r><w:t>Unrelated</w:t></w:r><w:ins w:id="4" w:author="Other" w:date="2026-01-01T00:00:00Z"/></w:p>"#,
            // Table row with live <w:trPr><w:ins .../></w:trPr>.
            r#"<w:tbl><w:tr><w:trPr><w:ins w:id="5" w:author="Other" w:date="2026-01-01T00:00:00Z"/></w:trPr><w:tc><w:p><w:r><w:t>Row</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            // Target para with own <w:pPr><w:rPr><w:ins .../></w:rPr></w:pPr> AND same-author <w:ins> wrapping citation.
            r#"<w:p><w:pPr><w:rPr><w:ins w:id="6" w:author="Editor" w:date="2026-01-01T00:00:00Z"/></w:rPr></w:pPr>"#,
            r#"<w:r><w:t>Target </w:t></w:r><w:ins w:id="7" w:author="Editor" w:date="2026-01-01T00:00:00Z">{f1}</w:ins></w:p>"#,
        ),
        f1 = f1,
    );
    let doc = wrap_doc(&body);

    let (updated_parts, rep) = remove_zotero_citation_fields(
        &[("word/document.xml", &doc)],
        &CiteRemoveOptions {
            field_ids: vec!["cidRm1".to_string()],
            keys: Vec::new(),
            track: true,
            author: Some("Editor".to_string()),
            sync_previews: false,
            style_mode: None,
            trim_whitespace: true,
        },
    )
    .unwrap();
    assert_eq!(rep.fields_removed, 1);
    let out = &updated_parts[0].1;
    verify_well_formed_xml(out).unwrap();

    // Only the emptied wrapper w:id="7" may be collapsed; all structural/unrelated markers must survive.
    assert!(
        !out.contains(r#"w:id="7""#),
        "emptied wrapper should collapse: {out}"
    );
    for kept_id in [
        r#"w:id="1""#,
        r#"w:id="3""#,
        r#"w:id="4""#,
        r#"w:id="5""#,
        r#"w:id="6""#,
    ] {
        assert!(out.contains(kept_id), "must preserve {kept_id} in {out}");
    }
}

#[test]
fn remove_trim_whitespace_handles_textbox_paragraphs_fallback_and_rprchange() {
    let e1 = sample_entry("K1", &[("Smith", "")], "2024");
    let e2 = sample_entry("K2", &[("Jones", "")], "2023");
    let f_outer =
        ZoteroLiveBuilder::build_field_xml("cidOuter", std::slice::from_ref(&e1), "1", true)
            .unwrap();
    let f_box =
        ZoteroLiveBuilder::build_field_xml("cidBox", std::slice::from_ref(&e1), "1", true).unwrap();
    let f_keep = ZoteroLiveBuilder::build_field_xml("cidKeep", &[e2], "2", true).unwrap();

    // Case 1: Citation only inside textbox inside outer paragraph (both Choice and Fallback present).
    let box_only_doc = wrap_doc(&format!(
        concat!(
            r#"<w:p><w:r><w:t>Outer text </w:t></w:r>"#,
            r#"<w:r><w:drawing><mc:AlternateContent><mc:Choice Requires="wps">"#,
            r#"<wp:inline><wp:docPr id="1" name="TB"/><wps:wsp><wps:txbx><w:txbxContent>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Inside box </w:t></w:r>{f_box}<w:r><w:t>.</w:t></w:r></w:p>"#,
            r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline>"#,
            r#"</mc:Choice><mc:Fallback><w:pict><v:rect><v:textbox><w:txbxContent>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Fallback box  </w:t></w:r><w:r><w:t>  keep</w:t></w:r></w:p>"#,
            r#"</w:txbxContent></v:textbox></v:rect></w:pict></mc:Fallback></mc:AlternateContent></w:drawing></w:r>"#,
            r#"<w:r><w:t xml:space="preserve">  tail.</w:t></w:r></w:p>"#,
        ),
        f_box = f_box,
    ));

    let (parts_box, rep_box) = remove_zotero_citation_fields(
        &[("word/document.xml", &box_only_doc)],
        &CiteRemoveOptions {
            field_ids: vec!["cidBox".to_string()],
            keys: Vec::new(),
            track: false,
            author: None,
            sync_previews: false,
            style_mode: None,
            trim_whitespace: true,
        },
    )
    .unwrap();
    assert_eq!(rep_box.fields_removed, 1);
    let out_box = &parts_box[0].1;
    verify_well_formed_xml(out_box).unwrap();
    let idx_box = DocumentIndex::parse(out_box).unwrap();
    assert_eq!(idx_box.paragraphs[1].plain_text, "Inside box.");
    assert!(out_box.contains("Fallback box  "));

    // Case 2: Both outer paragraph AND inner textbox paragraph have citations removed by key,
    // plus outer run adjacent to citation has <w:rPr><w:b/><w:rPrChange><w:rPr><w:i/></w:rPr></w:rPrChange></w:rPr>.
    let both_doc = wrap_doc(&format!(
        concat!(
            r#"<w:p><w:r><w:rPr><w:b/><w:rPrChange w:id="9" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:rPr><w:i/></w:rPr></w:rPrChange></w:rPr><w:t xml:space="preserve">Outer </w:t></w:r>"#,
            r#"{f_outer}<w:r><w:t xml:space="preserve"> end</w:t></w:r>"#,
            r#"<w:r><w:drawing><wp:inline><wp:docPr id="2" name="TB2"/><wps:wsp><wps:txbx><w:txbxContent>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Box </w:t></w:r>{f_box}<w:r><w:t>.</w:t></w:r></w:p>"#,
            r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r>"#,
            r#"<w:r><w:t>.</w:t></w:r></w:p><w:p>{f_keep}</w:p>"#,
        ),
        f_outer = f_outer,
        f_box = f_box,
        f_keep = f_keep,
    ));

    let (parts_both, rep_both) = remove_zotero_citation_fields(
        &[("word/document.xml", &both_doc)],
        &CiteRemoveOptions {
            field_ids: Vec::new(),
            keys: vec!["K1".to_string()],
            track: false,
            author: None,
            sync_previews: true,
            style_mode: Some(PreviewCiteStyle::NatureNumeric),
            trim_whitespace: true,
        },
    )
    .unwrap();
    assert_eq!(rep_both.fields_removed, 2);
    let out_both = &parts_both[0].1;
    verify_well_formed_xml(out_both).unwrap();
    let idx_both = DocumentIndex::parse(out_both).unwrap();
    assert_eq!(idx_both.paragraphs[0].plain_text, "Outer end.");
    assert_eq!(idx_both.paragraphs[1].plain_text, "Box.");
    assert_eq!(idx_both.paragraphs[2].plain_text, "1");
    assert!(out_both.contains(r#"<w:rPrChange w:id="9""#));
}

#[test]
fn remove_track_handles_rprchange_in_display_run_without_malformed_xml() {
    let e1 = sample_entry("K1", &[("Smith", "")], "2024");
    let f_base = ZoteroLiveBuilder::build_field_xml("cidRprC", &[e1], "[1]", false).unwrap();
    let f_rpr_change = f_base.replacen(
        r#"<w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="宋体" w:hAnsi="Times New Roman" w:cs="Times New Roman"/><w:sz w:val="24"/><w:szCs w:val="24"/></w:rPr><w:t>[1]</w:t></w:r>"#,
        concat!(
            r#"<w:r><w:rPr><w:b/>"#,
            r#"<w:rPrChange w:id="11" w:author="Ed" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:rPr><w:i/><w:vertAlign w:val="superscript"/></w:rPr>"#,
            r#"</w:rPrChange></w:rPr><w:t>[1]</w:t></w:r>"#,
        ),
        1,
    );
    assert!(f_rpr_change.contains("<w:rPrChange"));

    let doc = wrap_doc(&format!(
        "<w:p><w:r><w:t>Claim </w:t></w:r>{f_rpr_change}<w:r><w:t>.</w:t></w:r></w:p>"
    ));
    let (parts, rep) = remove_zotero_citation_fields(
        &[("word/document.xml", &doc)],
        &CiteRemoveOptions {
            field_ids: vec!["cidRprC".to_string()],
            keys: Vec::new(),
            track: true,
            author: Some("Reviewer".to_string()),
            sync_previews: false,
            style_mode: None,
            trim_whitespace: true,
        },
    )
    .unwrap();
    assert_eq!(rep.fields_removed, 1);
    assert_eq!(rep.tracked_deletions, 1);
    let out = &parts[0].1;
    verify_well_formed_xml(out).unwrap();
    assert!(out.contains("<w:delText>[1]</w:delText>"));
    assert!(out.contains(r#"<w:rPrChange w:id="11""#));
}

#[test]
fn revision_history_and_fallback_do_not_revert_live_formatting_or_super_and_detects_move_tags() {
    let e1 = sample_entry("K1", &[("Smith", "")], "2024");
    let e2 = sample_entry("K2", &[("Jones", "")], "2023");

    // 1. Live citation in IEEE [1] (Times New Roman 12pt, non-superscript), with <w:rPrChange> containing
    //    stale Calibri 9pt red superscript, plus <mc:Fallback> containing superscript, plus <w:del> containing superscript.
    let f1_base =
        ZoteroLiveBuilder::build_field_xml("cidHist1", &[e1.clone()], "[1]", false).unwrap();
    let f1_with_hist = f1_base.replacen(
        r#"<w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="宋体" w:hAnsi="Times New Roman" w:cs="Times New Roman"/><w:sz w:val="24"/><w:szCs w:val="24"/></w:rPr><w:t>[1]</w:t></w:r>"#,
        concat!(
            r#"<w:r><w:rPr>"#,
            r#"<w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/>"#,
            r#"<w:rPrChange w:id="1" w:author="Old" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:rPr><w:rFonts w:ascii="Calibri" w:eastAsia="SimSun" w:hAnsi="Calibri"/><w:sz w:val="18"/><w:color w:val="FF0000"/><w:vertAlign w:val="superscript"/></w:rPr>"#,
            r#"</w:rPrChange></w:rPr><w:t>[1]</w:t></w:r>"#,
            r#"<mc:AlternateContent><mc:Choice Requires="wps"/><mc:Fallback><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>[1]</w:t></w:r></mc:Fallback></mc:AlternateContent>"#,
        ),
        1,
    );
    let f2_ieee =
        ZoteroLiveBuilder::build_field_xml("cidHist2", &[e2.clone()], "[2]", false).unwrap();
    let doc = wrap_doc(&format!(
        "<w:p><w:r><w:t>A </w:t></w:r>{f1_with_hist}<w:r><w:t xml:space=\"preserve\"> and </w:t></w:r>{f2_ieee}</w:p>"
    ));

    // detect_zotero_track_changes_hazards must NOT falsely report <w:rPrChange> or <mc:Fallback> as a hazard.
    let idx0 = DocumentIndex::parse(&doc).unwrap();
    let hazards0 = detect_zotero_track_changes_hazards(&doc, &idx0);
    assert!(hazards0.is_empty(), "unexpected hazards: {hazards0:?}");

    // Syncing IEEE numeric must keep live Times New Roman 24 half-pt (and NOT change to Calibri/18/FF0000 or treat cur_has_super=true).
    let (synced_parts, sync_rep) = sync_zotero_citation_previews_in_parts_with_opts(
        &[("word/document.xml", &doc)],
        PreviewCiteStyle::IeeeNumeric,
        false,
    )
    .unwrap();
    // Already "[1]" with plainCitation="[1]" and non-superscript -> 0 updates!
    assert_eq!(
        sync_rep.fields_updated, 0,
        "should not misdetect super or stale format: {synced_parts:?}"
    );

    // Removing cidHist2 with style_mode=None & sync_previews=true exercises infer_preview_style_from_parts
    // and must infer IeeeNumeric (NOT Gbt7714Numeric superscript!) from f1_with_hist.
    let (_, rem_rep) = remove_zotero_citation_fields(
        &[("word/document.xml", &doc)],
        &CiteRemoveOptions {
            field_ids: vec!["cidHist2".to_string()],
            keys: Vec::new(),
            track: false,
            author: None,
            sync_previews: true,
            style_mode: None,
            trim_whitespace: true,
        },
    )
    .unwrap();
    assert_eq!(rem_rep.style, Some(PreviewCiteStyle::IeeeNumeric));

    // Also when syncing NatureNumeric (superscript) on f1_with_hist, extract_field_run_style must preserve Times New Roman 24, NOT Calibri 18 FF0000!
    let (mut nat_parts, nat_rep) = sync_zotero_citation_previews_in_parts_with_opts(
        &[("word/document.xml", &doc)],
        PreviewCiteStyle::NatureNumeric,
        false,
    )
    .unwrap();
    let nat_doc = nat_parts.pop().unwrap().1;
    assert_eq!(nat_rep.fields_updated, 2);
    assert!(nat_doc.contains(r#"w:ascii="Times New Roman""#));
    assert!(!nat_doc.contains(r#"w:ascii="Calibri""#));
    assert!(!nat_doc.contains(r#"w:val="FF0000""#));

    // 2. Shrink multi-item non-super field that has <w:rPrChange><w:rPr><w:vertAlign w:val="superscript"/></w:rPr></w:rPrChange>
    //    exercises payload_wants_super: must stay non-superscript!
    let f_multi_ieee = ZoteroLiveBuilder::build_field_xml(
        "cidShrinkSuper",
        &[e1.clone(), e2.clone()],
        "[1], [2]",
        false,
    )
    .unwrap();
    let f_multi_rprc = f_multi_ieee.replacen(
        r#"<w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="宋体" w:hAnsi="Times New Roman" w:cs="Times New Roman"/><w:sz w:val="24"/><w:szCs w:val="24"/></w:rPr><w:t>[1], [2]</w:t></w:r>"#,
        concat!(
            r#"<w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/>"#,
            r#"<w:rPrChange w:id="5" w:author="Old" w:date="2026-01-01T00:00:00Z"><w:rPr><w:vertAlign w:val="superscript"/></w:rPr></w:rPrChange>"#,
            r#"</w:rPr><w:t>[1], [2]</w:t></w:r>"#,
        ),
        1,
    );
    let shrink_doc = wrap_doc(&format!("<w:p>{f_multi_rprc}</w:p>"));
    let (shrunk_parts, shrink_rep) = remove_zotero_citation_fields(
        &[("word/document.xml", &shrink_doc)],
        &CiteRemoveOptions {
            field_ids: Vec::new(),
            keys: vec!["K2".to_string()],
            track: false,
            author: None,
            sync_previews: false,
            style_mode: None,
            trim_whitespace: true,
        },
    )
    .unwrap();
    assert_eq!(shrink_rep.fields_shrunk, 1);
    assert_eq!(shrink_rep.fields[0].display_after, "(Smith, 2024)");
    assert!(!shrunk_parts[0].1.contains(r#"w:val="superscript""#));

    // 3. w:moveFrom and w:moveTo inside a field MUST be caught by contains_revision_tag (hazards & guard).
    let f_move_from = f1_base.replacen(
        r#"<w:t>[1]</w:t></w:r>"#,
        r#"<w:t>[1]</w:t></w:r><w:moveFrom w:id="30" w:author="Mover" w:date="2026-01-01T00:00:00Z"><w:r><w:t>old</w:t></w:r></w:moveFrom>"#,
        1,
    );
    let f_move_to = f1_base
        .replacen("cidHist1", "cidMoveTo", 1)
        .replacen(
            r#"<w:t>[1]</w:t></w:r>"#,
            r#"<w:t>[1]</w:t></w:r><w:moveTo w:id="31" w:author="Mover" w:date="2026-01-01T00:00:00Z"><w:r><w:t>new</w:t></w:r></w:moveTo>"#,
            1,
        );
    let move_doc = wrap_doc(&format!("<w:p>{f_move_from}{f_move_to}</w:p>"));
    let move_idx = DocumentIndex::parse(&move_doc).unwrap();
    let move_hazards = detect_zotero_track_changes_hazards(&move_doc, &move_idx);
    assert_eq!(
        move_hazards.len(),
        2,
        "w:moveFrom and w:moveTo must be detected as hazards"
    );
    assert!(
        mutate_zotero_citation_items_with_opts(
            &move_doc,
            "cidHist1",
            &[ResolvedCitationItem {
                spec: CitationItemSpec {
                    key: e2.key.clone(),
                    ..Default::default()
                },
                entry: e2.clone(),
            }],
            &[],
            &[],
            &RunStyle::default(),
            false,
        )
        .is_err()
    );
    assert!(
        mutate_zotero_citation_items_with_opts(
            &move_doc,
            "cidMoveTo",
            &[ResolvedCitationItem {
                spec: CitationItemSpec {
                    key: e2.key.clone(),
                    ..Default::default()
                },
                entry: e2,
            }],
            &[],
            &[],
            &RunStyle::default(),
            false,
        )
        .is_err()
    );
}

#[test]
fn preserves_comment_and_bookmark_markers_in_remove_mutate_merge_and_guards_explicit_merge_tc() {
    let e1 = sample_entry("K1", &[("Smith", "")], "2024");
    let e2 = sample_entry("K2", &[("Jones", "")], "2023");
    let e3 = sample_entry("K3", &[("Lee", "")], "2022");

    let field_rpr = RunBuilder::from_style("", &RunStyle::default()).build_rpr_xml();
    let sep_marker = format!(r#"<w:r>{field_rpr}<w:fldChar w:fldCharType="separate"/></w:r>"#);
    let end_marker = format!(r#"<w:r>{field_rpr}<w:fldChar w:fldCharType="end"/></w:r>"#);

    let add_markers = |xml: String, cid: u32, bm_id: u32, bm_name: &str| -> String {
        xml.replacen(
            &sep_marker,
            &format!(r#"{sep_marker}<w:commentRangeStart w:id="{cid}"/><w:bookmarkStart w:id="{bm_id}" w:name="{bm_name}"/>"#),
            1,
        )
        .replacen(
            &end_marker,
            &format!(r#"<w:bookmarkEnd w:id="{bm_id}"/><w:commentRangeEnd w:id="{cid}"/><w:r><w:commentReference w:id="{cid}"/></w:r>{end_marker}"#),
            1,
        )
    };

    // 1. mutate preserves comments & bookmarks
    let f_mut = add_markers(
        ZoteroLiveBuilder::build_field_xml("cidMut", std::slice::from_ref(&e1), "1", true).unwrap(),
        70,
        10,
        "_RefMut",
    );
    let mut_doc = wrap_doc(&format!("<w:p>{f_mut}</w:p>"));
    let mut_res = mutate_zotero_citation_items_with_opts(
        &mut_doc,
        "cidMut",
        &[ResolvedCitationItem {
            spec: CitationItemSpec {
                key: e2.key.clone(),
                ..Default::default()
            },
            entry: e2.clone(),
        }],
        &[],
        &[],
        &RunStyle::default(),
        false,
    )
    .unwrap();
    verify_well_formed_xml(&mut_res.updated_doc_xml).unwrap();
    for expected in [
        r#"<w:commentRangeStart w:id="70"/>"#,
        r#"<w:commentRangeEnd w:id="70"/>"#,
        r#"<w:commentReference w:id="70"/>"#,
        r#"<w:bookmarkStart w:id="10" w:name="_RefMut"/>"#,
        r#"<w:bookmarkEnd w:id="10"/>"#,
    ] {
        assert!(
            mut_res.updated_doc_xml.contains(expected),
            "mutate dropped {expected}"
        );
    }

    // 2. remove preserves comments (in both track=false, track=true, and partial-key shrink)
    let f_rm_plain = add_markers(
        ZoteroLiveBuilder::build_field_xml("cidRmPlain", std::slice::from_ref(&e1), "1", true)
            .unwrap(),
        71,
        11,
        "_RefPlain",
    );
    let f_rm_track = add_markers(
        ZoteroLiveBuilder::build_field_xml("cidRmTrack", std::slice::from_ref(&e2), "2", true)
            .unwrap(),
        72,
        12,
        "_RefTrack",
    );
    let f_shrink = add_markers(
        ZoteroLiveBuilder::build_field_xml("cidShrink", &[e1.clone(), e3.clone()], "1,3", true)
            .unwrap(),
        73,
        13,
        "_RefShrink",
    );
    let rm_doc = wrap_doc(&format!(
        "<w:p><w:r><w:t>P </w:t></w:r>{f_rm_plain}<w:r><w:t>.</w:t></w:r></w:p><w:p>{f_rm_track}</w:p><w:p>{f_shrink}</w:p>"
    ));
    let (rm_plain_out, _) = remove_zotero_citation_fields(
        &[("word/document.xml", &rm_doc)],
        &CiteRemoveOptions {
            field_ids: vec!["cidRmPlain".to_string()],
            keys: Vec::new(),
            track: false,
            author: None,
            sync_previews: false,
            style_mode: None,
            trim_whitespace: true,
        },
    )
    .unwrap();
    for expected in [
        r#"<w:commentRangeStart w:id="71"/>"#,
        r#"<w:commentRangeEnd w:id="71"/>"#,
        r#"<w:commentReference w:id="71"/>"#,
        r#"<w:bookmarkStart w:id="11" w:name="_RefPlain"/>"#,
        r#"<w:bookmarkEnd w:id="11"/>"#,
    ] {
        assert!(
            rm_plain_out[0].1.contains(expected),
            "remove(track=false) dropped {expected}"
        );
    }

    let (rm_track_out, _) = remove_zotero_citation_fields(
        &[("word/document.xml", &rm_doc)],
        &CiteRemoveOptions {
            field_ids: vec!["cidRmTrack".to_string()],
            keys: Vec::new(),
            track: true,
            author: Some("Ed".to_string()),
            sync_previews: false,
            style_mode: None,
            trim_whitespace: true,
        },
    )
    .unwrap();
    for expected in [
        r#"<w:commentRangeStart w:id="72"/>"#,
        r#"<w:commentRangeEnd w:id="72"/>"#,
        r#"<w:commentReference w:id="72"/>"#,
        r#"<w:bookmarkStart w:id="12" w:name="_RefTrack"/>"#,
        r#"<w:bookmarkEnd w:id="12"/>"#,
    ] {
        assert!(
            rm_track_out[0].1.contains(expected),
            "remove(track=true) dropped {expected}"
        );
    }

    let (shrink_out, _) = remove_zotero_citation_fields(
        &[("word/document.xml", &rm_doc)],
        &CiteRemoveOptions {
            field_ids: vec!["cidShrink".to_string()],
            keys: vec!["K1".to_string()],
            track: false,
            author: None,
            sync_previews: false,
            style_mode: None,
            trim_whitespace: true,
        },
    )
    .unwrap();
    for expected in [
        r#"<w:commentRangeStart w:id="73"/>"#,
        r#"<w:commentRangeEnd w:id="73"/>"#,
        r#"<w:commentReference w:id="73"/>"#,
        r#"<w:bookmarkStart w:id="13" w:name="_RefShrink"/>"#,
        r#"<w:bookmarkEnd w:id="13"/>"#,
    ] {
        assert!(
            shrink_out[0].1.contains(expected),
            "remove(shrink) dropped {expected}"
        );
    }

    // 3. merge preserves comments & non-BREF bookmarks in BOTH target and absorbed fields
    let f_m1 = add_markers(
        ZoteroLiveBuilder::build_field_xml("cidM1", std::slice::from_ref(&e1), "1", true).unwrap(),
        81,
        21,
        "_RefM1",
    );
    let f_m2 = add_markers(
        ZoteroLiveBuilder::build_field_xml("cidM2", std::slice::from_ref(&e2), "2", true).unwrap(),
        82,
        22,
        "_RefM2",
    );
    let merge_doc = wrap_doc(&format!(
        r#"<w:p>{f_m1}<w:r><w:t xml:space="preserve">, </w:t></w:r>{f_m2}</w:p>"#
    ));
    let (merged_parts, merge_rep) = merge_zotero_citation_fields_in_parts(
        &[("word/document.xml", &merge_doc)],
        &CiteMergeOptions {
            field_ids: vec!["cidM1".to_string(), "cidM2".to_string()],
            adjacent: false,
            style_mode: Some(PreviewCiteStyle::NatureNumeric),
        },
    )
    .unwrap();
    assert_eq!(merge_rep.groups_merged, 1);
    let merged_xml = &merged_parts[0].1;
    verify_well_formed_xml(merged_xml).unwrap();
    for expected in [
        r#"<w:commentRangeStart w:id="81"/>"#,
        r#"<w:commentRangeEnd w:id="81"/>"#,
        r#"<w:commentReference w:id="81"/>"#,
        r#"<w:bookmarkStart w:id="21" w:name="_RefM1"/>"#,
        r#"<w:bookmarkEnd w:id="21"/>"#,
        r#"<w:commentRangeStart w:id="82"/>"#,
        r#"<w:commentRangeEnd w:id="82"/>"#,
        r#"<w:commentReference w:id="82"/>"#,
        r#"<w:bookmarkStart w:id="22" w:name="_RefM2"/>"#,
        r#"<w:bookmarkEnd w:id="22"/>"#,
    ] {
        assert!(merged_xml.contains(expected), "merge dropped {expected}");
    }

    // 4. Explicit-ID merge MUST reject fields overlapping Track Changes (<w:ins>, <w:del>, <w:moveFrom>, <w:moveTo>, or internal revision)
    let f_clean =
        ZoteroLiveBuilder::build_field_xml("cidOk", std::slice::from_ref(&e1), "1", true).unwrap();
    let f_tc =
        ZoteroLiveBuilder::build_field_xml("cidTc", std::slice::from_ref(&e2), "2", true).unwrap();
    for wrapper in [
        format!(r#"<w:ins w:id="99" w:author="Ed" w:date="2026-01-01T00:00:00Z">{f_tc}</w:ins>"#),
        format!(r#"<w:del w:id="99" w:author="Ed" w:date="2026-01-01T00:00:00Z">{f_tc}</w:del>"#),
        format!(r#"<w:moveFrom w:id="99" w:author="Ed" w:date="2026-01-01T00:00:00Z">{f_tc}</w:moveFrom>"#),
        format!(r#"<w:moveTo w:id="99" w:author="Ed" w:date="2026-01-01T00:00:00Z">{f_tc}</w:moveTo>"#),
        f_tc.replacen(
            r#"<w:t>2</w:t></w:r>"#,
            r#"<w:t>2</w:t></w:r><w:ins w:id="99" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>x</w:t></w:r></w:ins>"#,
            1,
        ),
    ] {
        let tc_doc = wrap_doc(&format!(r#"<w:p>{f_clean}{wrapper}</w:p>"#));
        let tc_err = merge_zotero_citation_fields_in_parts(
            &[("word/document.xml", &tc_doc)],
            &CiteMergeOptions {
                field_ids: vec!["cidOk".to_string(), "cidTc".to_string()],
                adjacent: false,
                style_mode: Some(PreviewCiteStyle::NatureNumeric),
            },
        );
        assert!(tc_err.is_err(), "explicit-ID merge must reject Track Changes field: {wrapper}");
    }

    // 5. fldSimple fields also preserve enclosed comment and bookmark markers across mutate and merge
    let simple_instr_1 = wordx_span::escape_xml_attr(
        r#" ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"cidS1","properties":{"plainCitation":"1"},"citationItems":[{"id":"K1","uris":["http://zotero.org/users/999/items/K1"],"itemData":{"id":"K1","type":"article-journal","title":"Title K1","author":[{"family":"Smith"}],"issued":{"date-parts":[[2024]]}}}]} "#,
    );
    let simple_instr_2 = wordx_span::escape_xml_attr(
        r#" ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"cidS2","properties":{"plainCitation":"2"},"citationItems":[{"id":"K2","uris":["http://zotero.org/users/999/items/K2"],"itemData":{"id":"K2","type":"article-journal","title":"Title K2","author":[{"family":"Jones"}],"issued":{"date-parts":[[2023]]}}}]} "#,
    );
    let fld_s1 = format!(
        r#"<w:fldSimple w:instr="{simple_instr_1}"><w:commentRangeStart w:id="91"/><w:bookmarkStart w:id="31" w:name="_RefS1"/><w:r><w:t>1</w:t></w:r><w:bookmarkEnd w:id="31"/><w:commentRangeEnd w:id="91"/><w:r><w:commentReference w:id="91"/></w:r></w:fldSimple>"#
    );
    let fld_s2 = format!(
        r#"<w:fldSimple w:instr="{simple_instr_2}"><w:commentRangeStart w:id="92"/><w:bookmarkStart w:id="32" w:name="_RefS2"/><w:r><w:t>2</w:t></w:r><w:bookmarkEnd w:id="32"/><w:commentRangeEnd w:id="92"/><w:r><w:commentReference w:id="92"/></w:r></w:fldSimple>"#
    );
    let simple_mut_doc = wrap_doc(&format!("<w:p>{fld_s1}</w:p>"));
    let simple_mut_res = mutate_zotero_citation_items_with_opts(
        &simple_mut_doc,
        "cidS1",
        &[ResolvedCitationItem {
            spec: CitationItemSpec {
                key: e3.key.clone(),
                ..Default::default()
            },
            entry: e3.clone(),
        }],
        &[],
        &[],
        &RunStyle::default(),
        false,
    )
    .unwrap();
    for expected in [
        r#"<w:commentRangeStart w:id="91"/>"#,
        r#"<w:commentRangeEnd w:id="91"/>"#,
        r#"<w:commentReference w:id="91"/>"#,
        r#"<w:bookmarkStart w:id="31" w:name="_RefS1"/>"#,
        r#"<w:bookmarkEnd w:id="31"/>"#,
    ] {
        assert!(
            simple_mut_res.updated_doc_xml.contains(expected),
            "fldSimple mutate dropped {expected}"
        );
    }

    let simple_merge_doc = wrap_doc(&format!(
        r#"<w:p>{fld_s1}<w:r><w:t xml:space="preserve">, </w:t></w:r>{fld_s2}</w:p>"#
    ));
    let (simple_merged_parts, _) = merge_zotero_citation_fields_in_parts(
        &[("word/document.xml", &simple_merge_doc)],
        &CiteMergeOptions {
            field_ids: vec!["cidS1".to_string(), "cidS2".to_string()],
            adjacent: false,
            style_mode: Some(PreviewCiteStyle::NatureNumeric),
        },
    )
    .unwrap();
    for expected in [
        r#"<w:commentRangeStart w:id="91"/>"#,
        r#"<w:commentRangeEnd w:id="91"/>"#,
        r#"<w:commentReference w:id="91"/>"#,
        r#"<w:bookmarkStart w:id="31" w:name="_RefS1"/>"#,
        r#"<w:bookmarkEnd w:id="31"/>"#,
        r#"<w:commentRangeStart w:id="92"/>"#,
        r#"<w:commentRangeEnd w:id="92"/>"#,
        r#"<w:commentReference w:id="92"/>"#,
        r#"<w:bookmarkStart w:id="32" w:name="_RefS2"/>"#,
        r#"<w:bookmarkEnd w:id="32"/>"#,
    ] {
        assert!(
            simple_merged_parts[0].1.contains(expected),
            "fldSimple merge dropped {expected}"
        );
    }
}

#[test]
fn unicode_uppercase_preserves_diacritics_in_gbt7714_surnames_and_initials() {
    let e_eu = sample_entry(
        "EU1",
        &[("Müller", "Éric"), ("Łukaszewski", "Åke-Øystein")],
        "2024",
    );
    let f_eu = ZoteroLiveBuilder::build_field_xml("cidEu", &[e_eu], "?", false).unwrap();
    let bibl = wordx_cite::build_zotero_bib_field_xml(&RunStyle::default());
    let doc = wrap_doc(&format!("<w:p>{f_eu}</w:p><w:p>{bibl}</w:p>"));

    let (mut upper_parts, _) = sync_zotero_citation_previews_in_parts_with_options(
        &[("word/document.xml", &doc)],
        PreviewCiteStyle::Gbt7714Numeric,
        SyncPreviewOptions {
            with_bib: true,
            bilingual: false,
            author_case: AuthorCase::Upper,
        },
    )
    .unwrap();
    let upper_doc = upper_parts.pop().unwrap().1;
    let upper_idx = DocumentIndex::parse(&upper_doc).unwrap();
    assert!(validate_citations(&upper_doc, &upper_idx).is_ok());
    let bib_text = &upper_idx.fields[1].display_text;
    assert!(
        bib_text.contains("MÜLLER É, ŁUKASZEWSKI Å Ø."),
        "expected Unicode uppercase in GBT7714 bib, got: {bib_text}"
    );

    let (mut apa_parts, _) = sync_zotero_citation_previews_in_parts_with_options(
        &[("word/document.xml", &doc)],
        PreviewCiteStyle::Apa7,
        SyncPreviewOptions {
            with_bib: true,
            bilingual: false,
            author_case: AuthorCase::Upper,
        },
    )
    .unwrap();
    let apa_doc = apa_parts.pop().unwrap().1;
    let apa_idx = DocumentIndex::parse(&apa_doc).unwrap();
    let apa_bib = &apa_idx.fields[1].display_text;
    assert!(
        apa_bib.contains("Müller, É., & Łukaszewski, Å. Ø."),
        "expected Unicode uppercase initials in APA bib, got: {apa_bib}"
    );
}

#[test]
fn detects_revision_after_unmatched_closing_tag_and_cleans_self_closing_rpr_and_bref_boundaries() {
    let e1 = sample_entry("K1", &[("Smith", "")], "2024");
    let e2 = sample_entry("K2", &[("Jones", "")], "2023");

    // 1. Field starts inside <w:hyperlink>, </w:hyperlink> closes inside field_slice,
    //    and <w:del> appears later inside the same field. contains_revision_tag MUST still detect it!
    let f_base = ZoteroLiveBuilder::build_field_xml("cidHyp", &[e1.clone()], "[1]", false).unwrap();
    let field_rpr = RunBuilder::from_style("", &RunStyle::default()).build_rpr_xml();
    let sep_marker = format!(r#"<w:r>{field_rpr}<w:fldChar w:fldCharType="separate"/></w:r>"#);
    let f_hyp = f_base
        .replacen(
            &sep_marker,
            &format!("</w:hyperlink>{sep_marker}"),
            1,
        )
        .replacen(
            r#"<w:t>[1]</w:t></w:r>"#,
            r#"<w:t>[1]</w:t></w:r><w:del w:id="41" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>old</w:delText></w:r></w:del>"#,
            1,
        );
    let hyp_doc = wrap_doc(&format!(r#"<w:p><w:hyperlink>{f_hyp}</w:p>"#));
    let hyp_idx = DocumentIndex::parse(&hyp_doc).unwrap();
    let hyp_hazards = detect_zotero_track_changes_hazards(&hyp_doc, &hyp_idx);
    assert_eq!(
        hyp_hazards.len(),
        1,
        "revision tag after unmatched closing tag inside field must be detected"
    );
    assert!(
        mutate_zotero_citation_items_with_opts(
            &hyp_doc,
            "cidHyp",
            &[ResolvedCitationItem {
                spec: CitationItemSpec {
                    key: e2.key.clone(),
                    ..Default::default()
                },
                entry: e2.clone(),
            }],
            &[],
            &[],
            &RunStyle::default(),
            false,
        )
        .is_err()
    );

    // 2. merge_zotero_citation_fields_in_parts absorbing field with ZOTERO_BREF_* crossing field boundary
    //    must remove both bookmarkStart and bookmarkEnd cleanly without leaving orphan bookmarkEnd,
    //    while preserving shared ZOTERO_BREF_* touching the surviving target field.
    let f_m1 =
        ZoteroLiveBuilder::build_field_xml("cidBm1", std::slice::from_ref(&e1), "1", true).unwrap();
    let f_m2 =
        ZoteroLiveBuilder::build_field_xml("cidBm2", std::slice::from_ref(&e2), "2", true).unwrap();
    let f_m2_bref = f_m2.replacen(
        &sep_marker,
        &format!(r#"{sep_marker}<w:bookmarkStart w:id="50" w:name="ZOTERO_BREF_M2Only"/>"#),
        1,
    );
    let merge_bref_doc = wrap_doc(&format!(
        concat!(
            r#"<w:p>"#,
            r#"<w:bookmarkStart w:id="51" w:name="ZOTERO_BREF_Shared"/>"#,
            r#"{f_m1}<w:r><w:t xml:space="preserve">, </w:t></w:r>{f_m2_bref}"#,
            r#"<w:bookmarkEnd w:id="50"/>"#,
            r#"<w:bookmarkEnd w:id="51"/>"#,
            r#"</w:p>"#,
        ),
        f_m1 = f_m1,
        f_m2_bref = f_m2_bref,
    ));
    let (merged_bref_parts, _) = merge_zotero_citation_fields_in_parts(
        &[("word/document.xml", &merge_bref_doc)],
        &CiteMergeOptions {
            field_ids: vec!["cidBm1".to_string(), "cidBm2".to_string()],
            adjacent: false,
            style_mode: Some(PreviewCiteStyle::NatureNumeric),
        },
    )
    .unwrap();
    let merged_bref_xml = &merged_bref_parts[0].1;
    verify_well_formed_xml(merged_bref_xml).unwrap();
    assert!(
        !merged_bref_xml.contains(r#"w:id="50""#),
        "exclusive crossing ZOTERO_BREF_M2Only must be fully removed without orphan bookmarkEnd: {merged_bref_xml}"
    );
    assert!(
        merged_bref_xml.contains(r#"<w:bookmarkStart w:id="51" w:name="ZOTERO_BREF_Shared"/>"#)
    );
    assert!(merged_bref_xml.contains(r#"<w:bookmarkEnd w:id="51"/>"#));

    // 3. trim_whitespace removes emptied run with self-closing <w:rPr/> instead of leaving <w:r><w:rPr/><w:t></w:t></w:r>.
    let f_ws =
        ZoteroLiveBuilder::build_field_xml("cidWs", std::slice::from_ref(&e1), "1", true).unwrap();
    let ws_doc = wrap_doc(&format!(
        r#"<w:p><w:r><w:t>Keep</w:t></w:r><w:r><w:rPr/><w:t xml:space="preserve"> </w:t></w:r>{f_ws}<w:r><w:t>.</w:t></w:r></w:p>"#
    ));
    let (ws_parts, _) = remove_zotero_citation_fields(
        &[("word/document.xml", &ws_doc)],
        &CiteRemoveOptions {
            field_ids: vec!["cidWs".to_string()],
            keys: Vec::new(),
            track: false,
            author: None,
            sync_previews: false,
            style_mode: None,
            trim_whitespace: true,
        },
    )
    .unwrap();
    let ws_xml = &ws_parts[0].1;
    assert!(
        !ws_xml.contains("<w:rPr/>"),
        "emptied whitespace run with self-closing <w:rPr/> should be deleted: {ws_xml}"
    );
    assert_eq!(
        DocumentIndex::parse(ws_xml).unwrap().paragraphs[0].plain_text,
        "Keep."
    );
}

#[test]
fn remove_track_same_author_ins_in_textbox_and_mixed_multi_run_style() {
    let e1 = sample_entry("K1", &[("Smith", "")], "2024");
    let e2 = sample_entry("K2", &[("Jones", "")], "2023");
    let f_box =
        ZoteroLiveBuilder::build_field_xml("cidBoxIns", std::slice::from_ref(&e1), "1", true)
            .unwrap();

    // Citation inside <w:txbxContent> wrapped in same-author <w:ins> alongside outer <w:ins>.
    let txbx_ins_doc = wrap_doc(&format!(
        concat!(
            r#"<w:p>"#,
            r#"<w:ins w:id="1" w:author="Editor" w:date="2026-01-01T00:00:00Z"><w:r><w:t>Outer</w:t></w:r></w:ins>"#,
            r#"<w:ins w:id="2" w:author="Editor" w:date="2026-01-01T00:00:00Z"/>"#,
            r#"<w:r><w:drawing><wp:inline><wp:docPr id="1" name="TB"/><wps:wsp><wps:txbx><w:txbxContent>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">In box </w:t></w:r><w:ins w:id="3" w:author="Editor" w:date="2026-01-01T00:00:00Z">{f_box}</w:ins></w:p>"#,
            r#"</w:txbxContent></wps:txbx></wps:wsp></wp:inline></w:drawing></w:r>"#,
            r#"</w:p>"#,
        ),
        f_box = f_box,
    ));
    let (txbx_parts, txbx_rep) = remove_zotero_citation_fields(
        &[("word/document.xml", &txbx_ins_doc)],
        &CiteRemoveOptions {
            field_ids: vec!["cidBoxIns".to_string()],
            keys: Vec::new(),
            track: true,
            author: Some("Editor".to_string()),
            sync_previews: false,
            style_mode: None,
            trim_whitespace: true,
        },
    )
    .unwrap();
    assert_eq!(txbx_rep.fields_removed, 1);
    let txbx_out = &txbx_parts[0].1;
    verify_well_formed_xml(txbx_out).unwrap();
    assert!(txbx_out.contains(r#"w:id="1""#));
    assert!(txbx_out.contains(r#"w:id="2""#));
    assert!(!txbx_out.contains(r#"w:id="3""#));

    // Multiple display runs after <w:fldChar w:fldCharType="separate"/>:
    // italicized prefix run (no font/size) followed by superscript citation run with Georgia 22 half-pt.
    let f_multi_base =
        ZoteroLiveBuilder::build_field_xml("cidMultiRun", &[e2], "?", false).unwrap();
    let f_multi_runs = f_multi_base.replacen(
        r#"<w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="宋体" w:hAnsi="Times New Roman" w:cs="Times New Roman"/><w:sz w:val="24"/><w:szCs w:val="24"/></w:rPr><w:t>?</w:t></w:r>"#,
        concat!(
            r#"<w:r><w:rPr><w:i/></w:rPr><w:t>see </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Georgia" w:hAnsi="Georgia"/><w:sz w:val="22"/><w:vertAlign w:val="superscript"/></w:rPr><w:t>9</w:t></w:r>"#,
        ),
        1,
    );
    let multi_doc = wrap_doc(&format!("<w:p>{f_multi_runs}</w:p>"));
    let (multi_parts, multi_rep) = sync_zotero_citation_previews_in_parts_with_opts(
        &[("word/document.xml", &multi_doc)],
        PreviewCiteStyle::NatureNumeric,
        false,
    )
    .unwrap();
    assert_eq!(multi_rep.fields_updated, 1);
    let multi_out = &multi_parts[0].1;
    assert!(multi_out.contains(r#"w:ascii="Georgia""#));
    assert!(multi_out.contains(r#"<w:sz w:val="22"/>"#));
    assert!(multi_out.contains(r#"<w:vertAlign w:val="superscript"/>"#));
}
