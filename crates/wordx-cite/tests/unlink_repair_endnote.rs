use serde_json::{Value, json};
use wordx_cite::custom_props::ensure_zotero_prefs;
use wordx_cite::detect::extract_zotero_json_slice;
use wordx_cite::{
    BibEntry, RepairOptions, SyncItemDataOptions, UnlinkScope, parse_endnote_en_cite_field,
    relink_plain_citations_in_parts, repair_citations_in_parts_with_options,
    sync_zotero_itemdata_in_parts, unformat_endnote_citations_in_parts, unlink_citations,
    unlink_citations_full, upgrade_temp_citations_in_parts, validate_citations,
};
use wordx_span::{DocumentIndex, RunStyle, verify_well_formed_xml};

fn wrap_doc(body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" mc:Ignorable="wps">{body}</w:document>"#
    )
}

fn sample_bib_entry(key: &str, author: &str, year: &str) -> BibEntry {
    BibEntry {
        key: key.to_string(),
        uri: format!("http://zotero.org/users/100/items/{key}"),
        title: format!("Study {key}"),
        first_author: author.to_string(),
        year: year.to_string(),
        csl_json: json!({
            "id": format!("http://zotero.org/users/100/items/{key}"),
            "citation-key": key,
            "type": "article-journal",
            "title": format!("Study {key}"),
            "author": [{ "family": author }],
            "issued": { "date-parts": [[year.parse::<i64>().unwrap_or(2020)]] }
        }),
    }
}

fn build_zotero_field(
    cid: &str,
    key: &str,
    author: &str,
    year: &str,
    disp: &str,
    sup: bool,
) -> String {
    let entry = sample_bib_entry(key, author, year);
    wordx_cite::ZoteroLiveBuilder::build_field_xml(cid, &[entry], disp, sup).unwrap()
}

#[test]
fn unlink_preserves_colocated_content_in_mixed_fldchar_runs_and_txbx() {
    let doc = wrap_doc(concat!(
        "<w:body><w:p>",
        r#"<w:r><w:t xml:space="preserve">Lead </w:t><w:fldChar w:fldCharType="begin"/></w:r>"#,
        r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"cidMix1"} </w:instrText></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="separate"/><w:drawing><wp:inline><w:txbxContent><w:p><w:r><w:t>Box</w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/><w:instrText> PAGE </w:instrText><w:fldChar w:fldCharType="end"/></w:r></w:p></w:txbxContent></wp:inline></w:drawing><w:footnoteReference w:id="2"/></w:r>"#,
        r#"<w:r><w:t>(Smith, 2020)</w:t><w:fldChar w:fldCharType="end"/></w:r>"#,
        "</w:p></w:body>",
    ));
    let idx = DocumentIndex::parse(&doc).unwrap();
    let (unlinked, rep) = unlink_citations(&doc, &idx, UnlinkScope::Zotero).unwrap();
    assert_eq!(rep.fields_unlinked, 1);
    verify_well_formed_xml(&unlinked).unwrap();
    assert!(unlinked.contains("Lead "));
    assert!(unlinked.contains("<w:drawing>"));
    assert!(unlinked.contains("<w:t>Box</w:t>"));
    assert!(unlinked.contains("<w:instrText> PAGE </w:instrText>"));
    assert!(unlinked.contains(r#"<w:footnoteReference w:id="2"/>"#));
    assert!(unlinked.contains("(Smith, 2020)"));
    assert!(!unlinked.contains("ZOTERO_ITEM"));
}

#[test]
fn unlink_single_run_fldchar_and_mendeley_sdt_wrapping_field_no_overlap() {
    let inner_field = build_zotero_field("cidSdt1", "K1", "Smith", "2020", "(Smith, 2020)", false);
    let doc = wrap_doc(&format!(
        concat!(
            "<w:body><w:p>",
            // Single-run sep == end
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {{"citationID":"cidSepEnd"}} </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/><w:t>(Alpha, 2021)</w:t><w:fldChar w:fldCharType="end"/></w:r>"#,
            // Single-run begin == sep == end
            r#"<w:r><w:fldChar w:fldCharType="begin"/><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {{"citationID":"cidAllInOne"}} </w:instrText><w:fldChar w:fldCharType="separate"/><w:t>(Beta, 2022)</w:t><w:fldChar w:fldCharType="end"/></w:r>"#,
            // Mendeley SDT wrapping a live citation field + ZOTERO_BREF inside
            r#"<w:sdt><w:sdtPr><w:tag w:val="MENDELEY_CITATION_v3_1"/></w:sdtPr><w:sdtContent><w:bookmarkStart w:id="9" w:name="ZOTERO_BREF_sdt1"/>{inner_field}<w:bookmarkEnd w:id="9"/></w:sdtContent></w:sdt>"#,
            "</w:p></w:body>",
        ),
        inner_field = inner_field,
    ));
    let idx = DocumentIndex::parse(&doc).unwrap();
    let (u1, rep1) = unlink_citations(&doc, &idx, UnlinkScope::All).unwrap();
    assert_eq!(rep1.fields_unlinked, 3);
    assert_eq!(rep1.sdt_unlinked, 1);
    verify_well_formed_xml(&u1).unwrap();
    let idx1 = DocumentIndex::parse(&u1).unwrap();
    assert!(idx1.fields.is_empty());
    assert!(idx1.sdt_citation_spans.is_empty());
    assert!(u1.contains("(Alpha, 2021)"));
    assert!(u1.contains("(Beta, 2022)"));
    assert!(u1.contains("(Smith, 2020)"));

    let (u2, rep2) = unlink_citations_full(&doc, &idx, UnlinkScope::All).unwrap();
    assert_eq!(rep2.fields_unlinked, 3);
    assert_eq!(rep2.sdt_unlinked, 1);
    assert_eq!(rep2.bookmarks_unlinked, 1);
    verify_well_formed_xml(&u2).unwrap();
    assert!(!u2.contains("ZOTERO_BREF_sdt1"));
    assert!(!u2.contains("ADDIN ZOTERO_ITEM"));
    assert!(!u2.contains("<w:sdt"));
}

#[test]
fn unlink_excludes_fallback_and_move_from_in_visible_wt_and_bref_scan() {
    let doc = wrap_doc(concat!(
        "<w:body><w:p>",
        // Unseparated EndNote field with fallback and moveFrom noise inside
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
        r#"<w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Real&lt;/Author&gt;&lt;Year&gt;2021&lt;/Year&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r>"#,
        r#"<mc:AlternateContent><mc:Choice Requires="wps"><w:r><w:t>(Real, 2021)</w:t></w:r></mc:Choice><mc:Fallback><w:r><w:t>FALLBACK</w:t></w:r></mc:Fallback></mc:AlternateContent>"#,
        r#"<w:moveFrom w:id="1" w:author="Ed"><w:r><w:t>MOVED</w:t></w:r></w:moveFrom>"#,
        r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        // Active ZOTERO_BREF vs excluded ones inside mc:Fallback and w:moveFrom
        r#"<w:bookmarkStart w:id="2" w:name="ZOTERO_BREF_active"/><w:r><w:t>1</w:t></w:r><w:bookmarkEnd w:id="2"/>"#,
        r#"<mc:AlternateContent><mc:Fallback><w:bookmarkStart w:id="3" w:name="ZOTERO_BREF_fb"/><w:r><w:t>x</w:t></w:r><w:bookmarkEnd w:id="3"/></mc:Fallback></mc:AlternateContent>"#,
        r#"<w:moveFrom w:id="4" w:author="Ed"><w:bookmarkStart w:id="5" w:name="ZOTERO_BREF_mf"/><w:r><w:t>y</w:t></w:r><w:bookmarkEnd w:id="5"/></w:moveFrom>"#,
        "</w:p></w:body>",
    ));
    let idx = DocumentIndex::parse(&doc).unwrap();
    let (unlinked, rep) = unlink_citations_full(&doc, &idx, UnlinkScope::All).unwrap();
    verify_well_formed_xml(&unlinked).unwrap();
    assert_eq!(rep.fields_unlinked, 1);
    assert_eq!(rep.bookmarks_unlinked, 1);
    assert!(unlinked.contains("(Real, 2021)"));
    assert!(!unlinked.contains("FALLBACK"));
    assert!(!unlinked.contains(">MOVED<"));
    assert!(!unlinked.contains("ZOTERO_BREF_active"));
    assert!(unlinked.contains("ZOTERO_BREF_fb"));
    assert!(unlinked.contains("ZOTERO_BREF_mf"));
}

#[test]
fn repair_unwrap_guards_container_boundaries_in_cases_2_and_3() {
    let f1 = build_zotero_field("cidC1", "K1", "Smith", "2020", "(Smith, 2020)", false);
    let f2 = build_zotero_field("cidC2", "K2", "Taylor", "2021", "(Taylor, 2021)", false);
    let f3 = build_zotero_field("cidC3", "K3", "Chen", "2022", "(Chen, 2022)", false);
    let f4 = build_zotero_field("cidC4", "K4", "Lee", "2023", "(Lee, 2023)", false);

    // Case 2 containers inside <w:ins>, plus Case 3 straddling <w:hyperlink>
    let doc = wrap_doc(&format!(
        concat!(
            "<w:body>",
            r#"<w:p><w:ins w:id="1" w:author="Ed"><w:hyperlink r:id="r1">{f1}</w:hyperlink></w:ins></w:p>"#,
            r#"<w:p><w:ins w:id="2" w:author="Ed"><w:sdt><w:sdtContent>{f2}</w:sdtContent></w:sdt></w:ins></w:p>"#,
            r#"<w:p><w:ins w:id="3" w:author="Ed"><w:smartTag w:element="date">{f3}</w:smartTag></w:ins></w:p>"#,
            r#"<w:p><w:ins w:id="4" w:author="Ed"><mc:AlternateContent><mc:Choice Requires="wps">{f4}</mc:Choice></mc:AlternateContent></w:ins></w:p>"#,
            r#"<w:p><w:ins w:id="5" w:author="Ed"><w:hyperlink r:id="r2"><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {{"citationID":"cidStrad","citationItems":[]}} </w:instrText></w:r></w:hyperlink></w:ins><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(Strad)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            "</w:body>",
        ),
        f1 = f1,
        f2 = f2,
        f3 = f3,
        f4 = f4,
    ));

    let res = repair_citations_in_parts_with_options(
        &[("word/document.xml", &doc)],
        None,
        RepairOptions {
            unwrap_track_hazards: true,
        },
    )
    .unwrap();
    let updated = res
        .updated_parts
        .first()
        .map(|(_, xml)| xml.as_str())
        .unwrap_or(&doc);
    verify_well_formed_xml(updated).unwrap();
    assert!(res.updated_parts.is_empty());
    assert!(res.report.unwrapped_track_hazards.is_empty());
    assert!(!res.report.warnings.is_empty());
}

#[test]
fn repair_endnote_container_boundaries_and_marker_preservation() {
    let doc = wrap_doc(concat!(
        "<w:body>",
        // Unbalanced EndNote field inside <w:hyperlink> followed by normal run outside hyperlink
        r#"<w:p><w:hyperlink r:id="r1"><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Smith&lt;/Author&gt;&lt;Year&gt;2020&lt;/Year&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r></w:hyperlink><w:r><w:t> outside</w:t></w:r></w:p>"#,
        // Balanced EndNote field with empty display and interleaved comment + bookmark markers
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Taylor&lt;/Author&gt;&lt;Year&gt;2023&lt;/Year&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:commentRangeStart w:id="5"/><w:bookmarkStart w:id="6" w:name="_RefEn"/><w:r><w:t></w:t></w:r><w:bookmarkEnd w:id="6"/><w:commentRangeEnd w:id="5"/><w:r><w:commentReference w:id="5"/></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        "</w:body>",
    ));

    let res = repair_citations_in_parts_with_options(
        &[("word/document.xml", &doc)],
        None,
        RepairOptions::default(),
    )
    .unwrap();
    assert_eq!(res.report.endnote_fields_repaired.len(), 2);
    let updated = &res.updated_parts[0].1;
    verify_well_formed_xml(updated).unwrap();
    let idx = DocumentIndex::parse(updated).unwrap();
    assert!(validate_citations(updated, &idx).is_ok());
    assert_eq!(idx.fields.len(), 2);
    assert_eq!(idx.fields[0].display_text, "(Smith, 2020)");
    assert!(updated.contains(" outside"));
    assert_eq!(idx.fields[1].display_text, "(Taylor, 2023)");
    assert!(updated.contains(r#"<w:commentRangeStart w:id="5"/>"#));
    assert!(updated.contains(r#"<w:commentRangeEnd w:id="5"/>"#));
    assert!(updated.contains(r#"<w:commentReference w:id="5"/>"#));
    assert!(updated.contains(r#"<w:bookmarkStart w:id="6" w:name="_RefEn"/>"#));
    assert!(updated.contains(r#"<w:bookmarkEnd w:id="6"/>"#));
}

#[test]
fn repair_gates_superscript_and_decouples_instr_and_display_report_flags() {
    let e1 = sample_bib_entry("K1", "Smith", "2020");
    let e2 = sample_bib_entry("K2", "Taylor", "2021");

    // 1. Non-superscript formattedCitation "(Smith, 2020)" with stale <w:vertAlign w:val="superscript"/> in rPrChange/run
    let f_nonsup = wordx_cite::ZoteroLiveBuilder::build_field_xml(
        "cidGate1",
        &[e1.clone()],
        "(Smith, 2020)",
        false,
    )
    .unwrap()
    .replace(
        "<w:t>(Smith, 2020)</w:t>",
        r#"<w:rPr><w:rPrChange w:id="9" w:author="Ed"><w:rPr><w:vertAlign w:val="superscript"/></w:rPr></w:rPrChange></w:rPr><w:t>stale</w:t>"#,
    );

    // 2. Broken RTF escape in instr + <w:ins> inside display (instr repaired, display skipped)
    let f_instr_only = wordx_cite::ZoteroLiveBuilder::build_field_xml("cidGate2", &[e1], "1", true)
        .unwrap()
        .replace(r"\\super", r"\super")
        .replace(
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r>"#,
            r#"<w:ins w:id="10" w:author="Ed"><w:r><w:t>stale</w:t></w:r></w:ins>"#,
        );

    // 3. <w:ins> inside instr (split instr) + stale display (instr skipped, display normalized)
    let f_disp_only = format!(
        concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:ins w:id="11" w:author="Ed"><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {{"citationID":"cidGate2","properties":{{"formattedCitation":"(Taylor, 2021)","plainCitation":"(Taylor, 2021)"}},"citationItems":[{{"id":"{uri}","uris":["{uri}"],"itemData":{item}}}]}} </w:instrText></w:r></w:ins>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>stale</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        ),
        uri = e2.uri,
        item = e2.csl_json,
    );

    let doc = wrap_doc(&format!(
        "<w:body><w:p>{f_nonsup}</w:p><w:p>{f_instr_only}</w:p><w:p>{f_disp_only}</w:p></w:body>"
    ));
    let (custom, _) = ensure_zotero_prefs(None, None, "sess_gate").unwrap();
    let res = repair_citations_in_parts_with_options(
        &[("word/document.xml", &doc)],
        Some(&custom),
        RepairOptions::default(),
    )
    .unwrap();

    // f_instr_only fixed RTF escapes (1), f_disp_only skipped ID reassignment -> 0 reassigned!
    assert_eq!(res.report.rtf_escapes_repaired.len(), 1);
    assert_eq!(
        res.report.rtf_escapes_repaired[0].citation_id.as_deref(),
        Some("cidGate2")
    );
    assert!(
        res.report.citation_ids_reassigned.is_empty(),
        "skipped instr rewrite must not report citation_ids_reassigned: {:?}",
        res.report.citation_ids_reassigned
    );
    // f_nonsup + f_disp_only normalized (2), f_instr_only skipped display -> NOT 3!
    assert_eq!(res.report.display_runs_normalized.len(), 2);

    let updated = &res.updated_parts[0].1;
    verify_well_formed_xml(updated).unwrap();
    let idx = DocumentIndex::parse(updated).unwrap();
    assert_eq!(idx.fields[0].display_text, "(Smith, 2020)");
    assert!(
        !idx.fields[0]
            .full_span
            .slice(updated)
            .contains("superscript")
    );
}

#[test]
fn upgrade_and_relink_inside_ins_avoid_duplicate_ids_and_empty_shells() {
    let lib = vec![
        sample_bib_entry("Smith2020", "Smith", "2020"),
        sample_bib_entry("Taylor2023", "Taylor", "2023"),
    ];

    let doc_upgrade = wrap_doc(concat!(
        "<w:body>",
        r#"<w:p><w:ins w:id="10" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>[@Smith2020]</w:t></w:r></w:ins></w:p>"#,
        r#"<w:p><w:ins w:id="20" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>See [@Smith2020] and [@Taylor2023] end</w:t></w:r></w:ins></w:p>"#,
        "</w:body>",
    ));
    let (mut up_parts, up_rep) =
        upgrade_temp_citations_in_parts(&[("word/document.xml", &doc_upgrade)], &lib, false)
            .unwrap();
    let up_xml = up_parts
        .pop()
        .map(|(_, xml)| xml)
        .unwrap_or_else(|| doc_upgrade.clone());
    assert_eq!(up_rep.markers_upgraded, 3);
    verify_well_formed_xml(&up_xml).unwrap();
    let up_idx = DocumentIndex::parse(&up_xml).unwrap();
    assert!(
        up_idx.revision_stats.duplicate_rev_ids.is_empty(),
        "duplicate rev ids: {:?}",
        up_idx.revision_stats.duplicate_rev_ids
    );
    assert!(
        !up_xml.contains(r#"w:id="10""#),
        "empty ins w:id=10 in {up_xml}"
    );
    assert!(
        !up_xml.contains(r#"Z"></w:ins>"#),
        "empty ins shell in {up_xml}"
    );
    assert!(validate_citations(&up_xml, &up_idx).is_ok());

    let doc_relink = wrap_doc(concat!(
        "<w:body>",
        r#"<w:p><w:ins w:id="30" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>(Smith, 2020)</w:t></w:r></w:ins></w:p>"#,
        r#"<w:p><w:ins w:id="40" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>See (Smith, 2020) and (Taylor, 2023) tail</w:t></w:r></w:ins></w:p>"#,
        "</w:body>",
    ));
    let (mut rel_parts, rel_rep) =
        relink_plain_citations_in_parts(&[("word/document.xml", &doc_relink)], &lib, false)
            .unwrap();
    let rel_xml = rel_parts
        .pop()
        .map(|(_, xml)| xml)
        .unwrap_or_else(|| doc_relink.clone());
    assert_eq!(rel_rep.markers_relinked, 3);
    verify_well_formed_xml(&rel_xml).unwrap();
    let rel_idx = DocumentIndex::parse(&rel_xml).unwrap();
    assert!(
        rel_idx.revision_stats.duplicate_rev_ids.is_empty(),
        "duplicate rev ids: {:?}",
        rel_idx.revision_stats.duplicate_rev_ids
    );
    assert!(
        !rel_xml.contains(r#"w:id="30""#),
        "empty ins w:id=30 in {rel_xml}"
    );
    assert!(
        !rel_xml.contains(r#"Z"></w:ins>"#),
        "empty ins shell in {rel_xml}"
    );
    assert!(validate_citations(&rel_xml, &rel_idx).is_ok());
}

#[test]
fn relink_tracks_ppr_rpr_change_txbx_move_from_self_closing_notes_and_dry_run() {
    let entries = vec![sample_bib_entry("Smith2020", "Smith", "2020")];

    let doc = wrap_doc(concat!(
        "<w:body>",
        // Normal run with rPrChange saying old superscript was removed (NOT superscript!) -> must NOT match numeric [1]
        r#"<w:p><w:r><w:t>Value </w:t></w:r><w:r><w:rPr><w:rPrChange w:id="1" w:author="Ed"><w:rPr><w:vertAlign w:val="superscript"/></w:rPr></w:rPrChange></w:rPr><w:t>1</w:t></w:r><w:r><w:t> and [1].</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>References</w:t></w:r></w:p>"#,
        // Reference entry with pPrChange Heading1 (must NOT exit References!) + txbxContent + moveFrom
        r#"<w:p><w:pPr><w:pPrChange w:id="2" w:author="Ed"><w:pPr><w:pStyle w:val="Heading1"/></w:pPr></w:pPrChange></w:pPr><w:r><w:t>[1] Smith, A. (2020). Study Smith2020.</w:t></w:r><w:r><w:drawing><wp:inline><w:txbxContent><w:p><w:r><w:t>BoxNoise</w:t></w:r></w:p></w:txbxContent></wp:inline></w:drawing></w:r><w:moveFrom w:id="3" w:author="Ed"><w:r><w:t>OldMove</w:t></w:r></w:moveFrom></w:p>"#,
        "</w:body>",
    ));
    // Self-closing separator footnotes before <w:footnote w:id="2">
    let footnotes = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:footnote w:type="separator" w:id="-1"/>"#,
        r#"<w:footnote w:type="continuationSeparator" w:id="0"/>"#,
        r#"<w:footnote w:id="2"><w:p><w:r><w:t>Note (Smith, 2020).</w:t></w:r></w:p></w:footnote>"#,
        r#"</w:footnotes>"#,
    );

    let (dry_parts, dry_rep) = relink_plain_citations_in_parts(
        &[
            ("word/document.xml", &doc),
            ("word/footnotes.xml", footnotes),
        ],
        &entries,
        true,
    )
    .unwrap();
    assert!(dry_rep.dry_run);
    assert_eq!(dry_rep.references_parsed, 1);
    assert_eq!(dry_rep.markers_scanned, 2);
    assert_eq!(dry_rep.markers_relinked, 0);
    assert_eq!(
        dry_parts.len(),
        2,
        "dry_run must return staged XML parts for --diff preview"
    );

    let (live_parts, live_rep) = relink_plain_citations_in_parts(
        &[
            ("word/document.xml", &doc),
            ("word/footnotes.xml", footnotes),
        ],
        &entries,
        false,
    )
    .unwrap();
    assert_eq!(live_rep.markers_relinked, 2);
    let fn_xml = &live_parts
        .iter()
        .find(|(p, _)| p == "word/footnotes.xml")
        .unwrap()
        .1;
    let fn_idx = DocumentIndex::parse(fn_xml).unwrap();
    let json_slice = extract_zotero_json_slice(&fn_idx.fields[0].instr_text).unwrap();
    let payload: Value = serde_json::from_str(json_slice).unwrap();
    assert_eq!(payload["properties"]["noteIndex"], 2);
}

#[test]
fn itemdata_sync_depth_tracking_isolates_rpr_change_txbx_nested_fld_and_dry_run() {
    let mut e = sample_bib_entry("SYNC1", "Zhang", "2024");
    e.csl_json["id"] = json!(701);
    let base_field =
        wordx_cite::ZoteroLiveBuilder::build_field_xml("cidItem1", &[e], "[1]", true).unwrap();

    // Inject <w:rPr><w:b/><w:rPrChange w:id="7" ...><w:rPr><w:i/></w:rPr></w:rPrChange></w:rPr>
    // onto the first <w:instrText> run, plus nested <w:fldChar> field, <w:txbxContent>, and <w:moveFrom>
    // inside the outer instruction region.
    let default_rpr = wordx_span::RunBuilder::from_style("", &RunStyle::default()).build_rpr_xml();
    let patched_field = base_field
        .replacen(
            &format!("{default_rpr}<w:instrText"),
            r#"<w:rPr><w:b/><w:rPrChange w:id="7" w:author="Ed"><w:rPr><w:i/></w:rPr></w:rPrChange></w:rPr><w:instrText"#,
            1,
        )
        .replacen(
            &format!(r#"<w:r>{default_rpr}<w:fldChar w:fldCharType="separate"/></w:r>"#),
            &format!(
                concat!(
                    r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> MERGEFIELD KeepNested </w:instrText></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
                    r#"<w:r><w:drawing><wp:inline><w:txbxContent><w:p><w:r><w:instrText> PAGE </w:instrText></w:r></w:p></w:txbxContent></wp:inline></w:drawing></w:r>"#,
                    r#"<w:moveFrom w:id="8" w:author="Ed"><w:r><w:instrText> MOVE_NOISE </w:instrText></w:r></w:moveFrom>"#,
                    r#"<w:r>{}<w:fldChar w:fldCharType="separate"/></w:r>"#,
                ),
                default_rpr,
            ),
            1,
        );

    let doc = wrap_doc(&format!("<w:body><w:p>{patched_field}</w:p></w:body>"));
    let csl_updates = vec![json!({
        "id": 701,
        "language": "en",
        "note": "Long metadata ".repeat(45),
    })];

    let dry_opts = SyncItemDataOptions {
        dry_run: true,
        detach_stale_uris: true,
        detach_uris: Vec::new(),
    };
    let (dry_parts, dry_rep) =
        sync_zotero_itemdata_in_parts(&[("word/document.xml", &doc)], &csl_updates, &dry_opts)
            .unwrap();
    assert!(dry_rep.dry_run);
    assert_eq!(dry_rep.fields_updated, 1);
    assert_eq!(
        dry_parts.len(),
        1,
        "dry_run must return staged XML for --diff preview"
    );

    let live_opts = SyncItemDataOptions {
        dry_run: false,
        detach_stale_uris: true,
        detach_uris: Vec::new(),
    };
    let (live_parts, _) =
        sync_zotero_itemdata_in_parts(&[("word/document.xml", &doc)], &csl_updates, &live_opts)
            .unwrap();
    let updated = &live_parts[0].1;
    verify_well_formed_xml(updated).unwrap();
    let idx = DocumentIndex::parse(updated).unwrap();
    assert!(validate_citations(updated, &idx).is_ok());
    assert!(
        idx.revision_stats.duplicate_rev_ids.is_empty(),
        "rPrChange w:id must not be cloned onto every 512-char chunk: {:?}",
        idx.revision_stats.duplicate_rev_ids
    );
    assert_eq!(updated.matches(r#"<w:rPrChange w:id="7""#).count(), 1);
    assert!(updated.contains("<w:b/>"));
    assert!(updated.contains("MERGEFIELD KeepNested"));
    assert!(updated.contains("<w:txbxContent>"));
    assert!(updated.contains("MOVE_NOISE"));
}

#[test]
fn endnote_multi_url_and_unformat_guards_reflist_revisions_and_anchors() {
    let instr = concat!(
        " ADDIN EN.CITE <EndNote><Cite><Author>Smith</Author><Year>2020</Year><RecNum>10</RecNum>",
        "<record><rec-number>10</rec-number><urls><related-urls>",
        "<url>https://example.org/paper</url>",
        "<url>https://example.org/supplement</url>",
        "</related-urls></urls></record></Cite></EndNote>"
    );
    let parsed = parse_endnote_en_cite_field(instr, None).unwrap();
    let rec = parsed.cites[0].record.as_ref().unwrap();
    assert_eq!(
        rec.url.as_deref(),
        Some("https://example.org/paper; https://example.org/supplement")
    );
    let (csl, _) = parsed.cites[0].to_csl_map().unwrap();
    assert_eq!(
        csl["URL"],
        json!("https://example.org/paper; https://example.org/supplement")
    );

    // Multi-paragraph EN.REFLIST + EN.CITE with comment/bookmark anchors + cross-revision EN.CITE
    let doc = wrap_doc(concat!(
        "<w:body>",
        // p0: EN.CITE with commentRange + commentReference + bookmark
        r#"<w:p><w:r><w:t>Fact </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:commentRangeStart w:id="11"/><w:bookmarkStart w:id="12" w:name="_KeepCite"/><w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Lee&lt;/Author&gt;&lt;Year&gt;2024&lt;/Year&gt;&lt;RecNum&gt;9&lt;/RecNum&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(Lee, 2024)</w:t></w:r><w:bookmarkEnd w:id="12"/><w:commentRangeEnd w:id="11"/><w:r><w:commentReference w:id="11"/></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        // p1: Cross-revision EN.CITE straddling </w:ins> -> must be guarded without corrupting XML
        r#"<w:p><w:ins w:id="20" w:author="Ed"><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Wu&lt;/Author&gt;&lt;Year&gt;2025&lt;/Year&gt;&lt;RecNum&gt;15&lt;/RecNum&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r></w:ins><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(Wu, 2025)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        // p2..p4: Multi-paragraph EN.REFLIST with Intro before begin, bookmark in middle, and Tail after end
        r#"<w:p><w:r><w:t>Intro </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN EN.REFLIST </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1. Lee (2024)</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:bookmarkStart w:id="13" w:name="_KeepBib"/><w:r><w:t>2. Wu (2025)</w:t></w:r><w:bookmarkEnd w:id="13"/></w:p>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:r><w:t>3. End</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t> Tail</w:t></w:r></w:p>"#,
        "</w:body>",
    ));

    let (mut parts, rep) =
        unformat_endnote_citations_in_parts(&[("word/document.xml", &doc)]).unwrap();
    let unformatted = parts
        .pop()
        .map(|(_, xml)| xml)
        .unwrap_or_else(|| doc.clone());
    verify_well_formed_xml(&unformatted).unwrap();
    assert_eq!(rep.fields_unformatted, 1);
    assert_eq!(rep.bib_fields_removed, 1);
    assert!(!rep.warnings.is_empty());

    // Comment & bookmark anchors preserved
    assert!(unformatted.contains(r#"<w:commentRangeStart w:id="11"/>"#));
    assert!(unformatted.contains(r#"<w:commentRangeEnd w:id="11"/>"#));
    assert!(unformatted.contains(r#"<w:commentReference w:id="11"/>"#));
    assert!(unformatted.contains(r#"<w:bookmarkStart w:id="12" w:name="_KeepCite"/>"#));
    assert!(unformatted.contains(r#"<w:bookmarkEnd w:id="12"/>"#));
    assert!(unformatted.contains(r#"<w:bookmarkStart w:id="13" w:name="_KeepBib"/>"#));
    assert!(unformatted.contains(r#"<w:bookmarkEnd w:id="13"/>"#));

    // Multi-paragraph EN.REFLIST did NOT collapse Intro and Tail into one paragraph
    assert!(!unformatted.contains("ADDIN EN.REFLIST"));
    let idx_after = DocumentIndex::parse(&unformatted).unwrap();
    let texts: Vec<&str> = idx_after
        .paragraphs
        .iter()
        .map(|p| p.plain_text.as_str())
        .collect();
    assert!(texts.contains(&"Intro "), "paragraphs: {texts:?}");
    assert!(texts.contains(&" Tail"), "paragraphs: {texts:?}");
    assert!(!texts.iter().any(|t| t.contains("Intro  Tail")));
}

#[test]
fn repair_guards_move_from_and_move_to_inside_field_instr_and_disp() {
    let e1 = sample_bib_entry("M1", "Smith", "2020");
    let e2 = sample_bib_entry("M2", "Taylor", "2021");

    // 1. Zotero field whose begin is outside revision, but display contains <w:moveFrom>
    let f_move_disp = format!(
        concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {{"citationID":"cidMove1","properties":{{"formattedCitation":"(Smith, 2020)","plainCitation":"(Smith, 2020)"}},"citationItems":[{{"id":"{uri}","uris":["{uri}"],"itemData":{item}}}]}} </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:moveFrom w:id="50" w:author="Ed"><w:r><w:t>stale</w:t></w:r></w:moveFrom>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        ),
        uri = e1.uri,
        item = e1.csl_json,
    );

    // 2. Zotero field with broken RTF in instr + <w:moveTo> inside display (instr must still repair, disp must be skipped)
    let f_move_to_disp = format!(
        concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {{"citationID":"cidMove2","properties":{{"formattedCitation":"{{\super 1}}","plainCitation":"1"}},"citationItems":[{{"id":"{uri}","uris":["{uri}"],"itemData":{item}}}]}} </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:moveTo w:id="51" w:author="Ed"><w:r><w:t>moved</w:t></w:r></w:moveTo>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        ),
        uri = e1.uri,
        item = e1.csl_json,
    );

    // 3. Zotero field with <w:moveFrom> inside instr (duplicate ID cidMove1 -> instr rewrite must skip, disp normalizes)
    let f_move_instr = format!(
        concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {{"citationID":"cidMove1","properties":{{"formattedCitation":"(Taylor, 2021)","plainCitation":"(Taylor, 2021)"}},"citationItems":[{{"id":"{uri}","uris":["{uri}"],"itemData":{item}}}]}} </w:instrText></w:r>"#,
            r#"<w:moveFrom w:id="52" w:author="Ed"><w:r><w:instrText> OLD </w:instrText></w:r></w:moveFrom>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>stale</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        ),
        uri = e2.uri,
        item = e2.csl_json,
    );

    // 4. EndNote field whose display contains <w:moveFrom>
    let en_move_disp = concat!(
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
        r#"<w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Chen&lt;/Author&gt;&lt;Year&gt;2022&lt;/Year&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
        r#"<w:moveFrom w:id="53" w:author="Ed"><w:r><w:t></w:t></w:r></w:moveFrom>"#,
        r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
    );

    let doc = wrap_doc(&format!(
        "<w:body><w:p>{f_move_disp}</w:p><w:p>{f_move_to_disp}</w:p><w:p>{f_move_instr}</w:p><w:p>{en_move_disp}</w:p></w:body>"
    ));

    // unwrap_track_hazards must detect <w:moveFrom> inside f_move_disp, f_move_instr, and en_move_disp as unrecoverable
    let unwrap_res = repair_citations_in_parts_with_options(
        &[("word/document.xml", &doc)],
        None,
        RepairOptions {
            unwrap_track_hazards: true,
        },
    )
    .unwrap();
    assert_eq!(
        unwrap_res.report.unrecoverable_track_hazards.len(),
        3,
        "expected all three fields containing <w:moveFrom> to be reported unrecoverable: {:?}",
        unwrap_res.report
    );

    // repair_citations_in_parts_with_options must NOT delete <w:moveFrom> or <w:moveTo>
    let (custom, _) = ensure_zotero_prefs(None, None, "sess_move").unwrap();
    let rep_res = repair_citations_in_parts_with_options(
        &[("word/document.xml", &doc)],
        Some(&custom),
        RepairOptions::default(),
    )
    .unwrap();
    let updated = &rep_res.updated_parts[0].1;
    verify_well_formed_xml(updated).unwrap();
    assert!(updated.contains(r#"<w:moveFrom w:id="50""#));
    assert!(updated.contains(r#"<w:moveTo w:id="51""#));
    assert!(updated.contains(r#"<w:moveFrom w:id="52""#));
    assert!(updated.contains(r#"<w:moveFrom w:id="53""#));
    assert_eq!(rep_res.report.rtf_escapes_repaired.len(), 1);
    assert!(rep_res.report.endnote_fields_repaired.is_empty());
    assert!(rep_res.report.citation_ids_reassigned.is_empty());
    assert_eq!(rep_res.report.display_runs_normalized.len(), 1);
}

#[test]
fn endnote_unformat_guards_enclosing_del_and_move_from_revisions() {
    let en_cite = concat!(
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
        r#"<w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Smith&lt;/Author&gt;&lt;Year&gt;2020&lt;/Year&gt;&lt;RecNum&gt;41&lt;/RecNum&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
        r#"<w:r><w:t>(Smith, 2020)</w:t></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
    );
    let en_reflist = concat!(
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
        r#"<w:r><w:instrText> ADDIN EN.REFLIST </w:instrText></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
        r#"<w:r><w:t>Smith (2020)</w:t></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
    );
    let doc = wrap_doc(&format!(
        concat!(
            "<w:body>",
            r#"<w:p><w:del w:id="1" w:author="Ed">{en_cite}</w:del></w:p>"#,
            r#"<w:p><w:moveFrom w:id="2" w:author="Ed">{en_reflist}</w:moveFrom></w:p>"#,
            "</w:body>",
        ),
        en_cite = en_cite,
        en_reflist = en_reflist,
    ));

    let (mut parts, rep) =
        unformat_endnote_citations_in_parts(&[("word/document.xml", &doc)]).unwrap();
    assert!(parts.is_empty());
    let unformatted = parts
        .pop()
        .map(|(_, xml)| xml)
        .unwrap_or_else(|| doc.clone());
    verify_well_formed_xml(&unformatted).unwrap();
    assert_eq!(rep.fields_unformatted, 0);
    assert_eq!(rep.bib_fields_removed, 0);
    assert_eq!(rep.warnings.len(), 2);
    assert_eq!(unformatted, doc);
}

#[test]
fn unlink_begin_eq_sep_and_endnote_reflist_table_cell_boundaries() {
    // 1. Single-run begin == sep followed by separate display and end runs
    let doc_unlink = wrap_doc(concat!(
        "<w:body><w:p>",
        r#"<w:r><w:fldChar w:fldCharType="begin"/><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"cidBeginSep"} </w:instrText><w:fldChar w:fldCharType="separate"/></w:r>"#,
        r#"<w:r><w:t>(Gamma, 2023)</w:t></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        "</w:p></w:body>",
    ));
    let idx_u = DocumentIndex::parse(&doc_unlink).unwrap();
    let (unlinked, rep_u) = unlink_citations(&doc_unlink, &idx_u, UnlinkScope::All).unwrap();
    verify_well_formed_xml(&unlinked).unwrap();
    assert_eq!(rep_u.fields_unlinked, 1);
    assert!(unlinked.contains("(Gamma, 2023)"));
    assert!(!unlinked.contains("ADDIN ZOTERO_ITEM"));

    // 2. Multi-paragraph EN.REFLIST inside one <w:tc> cell removes cleanly, while cross-cell is guarded
    let doc_tc = wrap_doc(concat!(
        "<w:body><w:tbl><w:tr>",
        "<w:tc>",
        r#"<w:p><w:r><w:t>CellIntro </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN EN.REFLIST </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1. Ref</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>2. Ref</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t> CellTail</w:t></w:r></w:p>"#,
        "</w:tc>",
        "<w:tc>",
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN EN.REFLIST </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>A</w:t></w:r></w:p>"#,
        "</w:tc>",
        "<w:tc>",
        r#"<w:p><w:r><w:t>B</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        "</w:tc>",
        "</w:tr></w:tbl></w:body>",
    ));
    let (mut parts, rep_tc) =
        unformat_endnote_citations_in_parts(&[("word/document.xml", &doc_tc)]).unwrap();
    let unformatted = parts
        .pop()
        .map(|(_, xml)| xml)
        .unwrap_or_else(|| doc_tc.clone());
    verify_well_formed_xml(&unformatted).unwrap();
    assert_eq!(rep_tc.bib_fields_removed, 1);
    assert!(!rep_tc.warnings.is_empty());
    assert!(unformatted.contains("CellIntro "));
    assert!(unformatted.contains(" CellTail"));
    // Cross-cell EN.REFLIST preserved untouched
    assert_eq!(unformatted.matches("ADDIN EN.REFLIST").count(), 1);
}
