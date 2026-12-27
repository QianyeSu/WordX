use std::collections::{BTreeMap, BTreeSet};

use wordx_review::{
    ChartUpdateSpec, EditOptions, FigureAuditExtendedOptions, MergePackageRead, MergePackageWrite,
    NestedXlsxPackage, ReviewError, SdtKind, SdtSelector, TableFromCsvOptions, TemplateFillOptions,
    TemplateValue, audit_figures_with_opts, fill_templates_in_parts, fix_figure_margin_overflows,
    inspect_chart, list_figures, sdt_get, sdt_list, sdt_set, table_delete_row_tracked,
    table_from_csv, table_merge_cells, table_set_col_widths, table_style_three_line,
    toggle_checkbox, update_chart_data,
};
use wordx_span::{DocumentIndex, parse_table_structure, verify_well_formed_xml};

struct MemPkg {
    parts: BTreeMap<String, Vec<u8>>,
}

impl MemPkg {
    fn new() -> Self {
        Self {
            parts: BTreeMap::new(),
        }
    }

    fn insert_str(&mut self, name: &str, body: &str) {
        self.parts
            .insert(name.to_string(), body.as_bytes().to_vec());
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
        std::str::from_utf8(bytes)
            .map(str::to_string)
            .map_err(|e| ReviewError::Xml(e.to_string()))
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

struct MemXlsx {
    parts: BTreeMap<String, String>,
}

impl MemXlsx {
    fn encode(&self) -> Vec<u8> {
        let mut out = String::new();
        for (k, v) in &self.parts {
            out.push_str("===PART:");
            out.push_str(k);
            out.push_str("===\n");
            out.push_str(v);
            out.push_str("\n===END===\n");
        }
        out.into_bytes()
    }

    fn decode(bytes: &[u8]) -> Result<Self, ReviewError> {
        let text = std::str::from_utf8(bytes).map_err(|e| ReviewError::Xml(e.to_string()))?;
        let mut parts = BTreeMap::new();
        let mut rest = text;
        while let Some(pos) = rest.find("===PART:") {
            let after = &rest[pos + 8..];
            let end_name = after
                .find("===\n")
                .ok_or_else(|| ReviewError::Edit("malformed xlsx part header".to_string()))?;
            let name = after[..end_name].to_string();
            let body_start = &after[end_name + 4..];
            let end_body = body_start
                .find("\n===END===\n")
                .ok_or_else(|| ReviewError::Edit("malformed xlsx part footer".to_string()))?;
            parts.insert(name, body_start[..end_body].to_string());
            rest = &body_start[end_body + 11..];
        }
        Ok(Self { parts })
    }
}

impl NestedXlsxPackage for MemXlsx {
    fn has_part(&self, name: &str) -> bool {
        self.parts.contains_key(name)
    }

    fn part_names(&self) -> Vec<String> {
        self.parts.keys().cloned().collect()
    }

    fn read_part_string(&self, name: &str) -> Result<String, ReviewError> {
        self.parts
            .get(name)
            .cloned()
            .ok_or_else(|| ReviewError::Edit(format!("missing xlsx part {name}")))
    }

    fn set_part_string(&mut self, name: &str, content: &str) {
        self.parts.insert(name.to_string(), content.to_string());
    }

    fn into_bytes(self: Box<Self>) -> Result<Vec<u8>, ReviewError> {
        Ok(self.encode())
    }
}

#[test]
fn table_edit_csv_in_tc_and_untracked_delete_row_and_vmerge_and_grid_change_and_checkbox() {
    // 1. table_from_csv targeting <w:tc> preserves trailing <w:p/> when needed
    let tc_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>CellAnchor</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let (with_nested, _) = table_from_csv(
        tc_doc,
        "A,B\n1,2\n",
        &TableFromCsvOptions {
            after: Some("CellAnchor".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    verify_well_formed_xml(&with_nested).unwrap();
    assert!(with_nested.contains("</w:tbl><w:p/></w:tc>"));

    // When <w:tc> already has a following <w:p>, do not append an extra <w:p/>
    let tc_doc_trailing = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>CellAnchor</w:t></w:r></w:p><w:p><w:r><w:t>After</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        r#"<w:sectPr/></w:body></w:document>"#,
    );
    let (with_nested2, _) = table_from_csv(
        tc_doc_trailing,
        "A,B\n1,2\n",
        &TableFromCsvOptions {
            after: Some("CellAnchor".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!with_nested2.contains("<w:p/><w:p>"));

    // 2. Untracked table_delete_row_tracked refuses to delete the last remaining row
    let one_row = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Only</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        r#"</w:body></w:document>"#,
    );
    let untracked_opts = EditOptions::default();
    assert!(table_delete_row_tracked(one_row, 0, 0, &untracked_opts).is_err());

    let tracked_opts = EditOptions {
        track_changes: true,
        author: "Ed".to_string(),
        date_iso: Some("2026-01-01T00:00:00Z".to_string()),
        ..Default::default()
    };
    let (tracked_del, _) = table_delete_row_tracked(one_row, 0, 0, &tracked_opts).unwrap();
    verify_well_formed_xml(&tracked_del).unwrap();
    assert!(tracked_del.contains("<w:del "));

    // 3. vMerge boundary integrity in table_merge_cells (3x2 table with col 0 vMerged 0..=2)
    let vmerge_3x2 = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
        r#"<w:tr><w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>V0</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>R0C1</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"<w:tr><w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc><w:tc><w:p><w:r><w:t>R1C1</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"<w:tr><w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc><w:tc><w:p><w:r><w:t>R2C1</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"</w:tbl></w:body></w:document>"#,
    );
    assert!(table_merge_cells(vmerge_3x2, 0, 0, 0, 0, 1).is_err());
    assert!(table_merge_cells(vmerge_3x2, 0, 1, 0, 1, 1).is_err());
    let merged_full = table_merge_cells(vmerge_3x2, 0, 0, 0, 2, 1).unwrap();
    verify_well_formed_xml(&merged_full).unwrap();

    // 4. <w:tblGridChange> tracking in scan_table_pr_slots and parse_tbl_grid_col_widths
    let grid_change_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
        r#"<w:tblPr><w:tblW w:w="6000" w:type="dxa"/><w:jc w:val="left"/></w:tblPr>"#,
        r#"<w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/>"#,
        r#"<w:tblGridChange w:id="50" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="5000"/></w:tblGrid></w:tblGridChange>"#,
        r#"</w:tblGrid>"#,
        r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"</w:tbl></w:body></w:document>"#,
    );
    let widths_out = table_set_col_widths(grid_change_doc, 0, &[2500, 3500], false, 0).unwrap();
    verify_well_formed_xml(&widths_out).unwrap();
    assert!(widths_out.contains(r#"<w:tblGridChange w:id="50""#));
    assert!(widths_out.contains(r#"<w:gridCol w:w="2500"/><w:gridCol w:w="3500"/>"#));
    let (styled, _) = table_style_three_line(grid_change_doc, 0).unwrap();
    verify_well_formed_xml(&styled).unwrap();

    // 5. try_toggle_w14_checkbox: rfind targeting, mc:Fallback/w:del/w:moveFrom skip, paired w14:checked
    let mixed_cb_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><w:body>"#,
        r#"<w:p>"#,
        r#"<w:del w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:sdt><w:sdtPr><w:alias w:val="OptionB"/><w14:checkbox><w14:checked w14:val="0"/></w14:checkbox></w:sdtPr><w:sdtContent><w:r><w:delText>☐</w:delText></w:r></w:sdtContent></w:sdt></w:del>"#,
        r#"<w:moveFrom w:id="2" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:sdt><w:sdtPr><w:alias w:val="OptionB"/><w14:checkbox><w14:checked w14:val="0"/></w14:checkbox></w:sdtPr><w:sdtContent><w:r><w:t>☐</w:t></w:r></w:sdtContent></w:sdt></w:moveFrom>"#,
        r#"<mc:AlternateContent><mc:Choice Requires="w14"><w:r><w:t/></w:r></mc:Choice><mc:Fallback><w:sdt><w:sdtPr><w:alias w:val="OptionB"/><w14:checkbox><w14:checked w14:val="0"/></w14:checkbox></w:sdtPr><w:sdtContent><w:r><w:t>☐</w:t></w:r></w:sdtContent></w:sdt></mc:Fallback></mc:AlternateContent>"#,
        r#"<w:sdt><w:sdtPr><w14:checkbox><w14:checked w14:val="0"></w14:checked></w14:checkbox></w:sdtPr><w:sdtContent><w:r><w:t>☐</w:t></w:r></w:sdtContent></w:sdt><w:r><w:t> OptionA  </w:t></w:r>"#,
        r#"<w:sdt><w:sdtPr><w14:checkbox><w14:checked w14:val="0"></w14:checked></w14:checkbox></w:sdtPr><w:sdtContent><w:r><w:t>☐</w:t></w:r></w:sdtContent></w:sdt><w:r><w:t> OptionB</w:t></w:r>"#,
        r#"</w:p></w:body></w:document>"#,
    );
    let idx_cb = DocumentIndex::parse(mixed_cb_doc).unwrap();
    let (cb_out, rep_cb) =
        toggle_checkbox(mixed_cb_doc, &idx_cb, "OptionB", true, &untracked_opts).unwrap();
    verify_well_formed_xml(&cb_out).unwrap();
    assert_eq!(rep_cb.action, "w14_checkbox");
    assert!(cb_out.contains(r#"<w14:checked w14:val="1"/>"#));
    assert_eq!(cb_out.matches(r#"w14:val="1""#).count(), 1);
    assert!(cb_out.contains("☐</w:t></w:r></w:sdtContent></w:sdt><w:r><w:t> OptionA"));
    assert!(cb_out.contains("☒</w:t></w:r></w:sdtContent></w:sdt><w:r><w:t> OptionB"));

    // Toggling the already-checked ☒ OptionB back to false must target OptionB (not OptionA)
    let idx_cb2 = DocumentIndex::parse(&cb_out).unwrap();
    let (cb_uncheck, rep_cb2) =
        toggle_checkbox(&cb_out, &idx_cb2, "OptionB", false, &untracked_opts).unwrap();
    verify_well_formed_xml(&cb_uncheck).unwrap();
    assert_eq!(rep_cb2.action, "w14_checkbox");
    assert_eq!(cb_uncheck.matches(r#"w14:val="1""#).count(), 0);
    assert!(cb_uncheck.contains("☐</w:t></w:r></w:sdtContent></w:sdt><w:r><w:t> OptionA"));
    assert!(cb_uncheck.contains("☐</w:t></w:r></w:sdtContent></w:sdt><w:r><w:t> OptionB"));

    // Label preceding single w14:checkbox SDT ("OptionA ☐") must also target the SDT
    let label_before_box = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body><w:p>"#,
        r#"<w:r><w:t>AcceptTerms </w:t></w:r>"#,
        r#"<w:sdt><w:sdtPr><w14:checkbox><w14:checked w14:val="0"/></w14:checkbox></w:sdtPr><w:sdtContent><w:r><w:t>☐</w:t></w:r></w:sdtContent></w:sdt>"#,
        r#"</w:p></w:body></w:document>"#,
    );
    let idx_lbb = DocumentIndex::parse(label_before_box).unwrap();
    let (lbb_out, rep_lbb) = toggle_checkbox(
        label_before_box,
        &idx_lbb,
        "AcceptTerms",
        true,
        &untracked_opts,
    )
    .unwrap();
    verify_well_formed_xml(&lbb_out).unwrap();
    assert_eq!(rep_lbb.action, "w14_checkbox");
    assert!(lbb_out.contains(r#"<w14:checked w14:val="1"/>"#));
    assert!(lbb_out.contains("☒"));

    // Mixed w14:checkbox SDT + plain Unicode □OptionB on same paragraph must target Unicode □OptionB!
    let mixed_unicode_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body><w:p>"#,
        r#"<w:sdt><w:sdtPr><w14:checkbox><w14:checked w14:val="0"/></w14:checkbox></w:sdtPr><w:sdtContent><w:r><w:t>☐</w:t></w:r></w:sdtContent></w:sdt>"#,
        r#"<w:r><w:t> OptionA  □OptionB</w:t></w:r>"#,
        r#"</w:p></w:body></w:document>"#,
    );
    let idx_mu = DocumentIndex::parse(mixed_unicode_doc).unwrap();
    let (mu_out, rep_mu) =
        toggle_checkbox(mixed_unicode_doc, &idx_mu, "OptionB", true, &untracked_opts).unwrap();
    verify_well_formed_xml(&mu_out).unwrap();
    assert_eq!(rep_mu.action, "replace_text");
    assert!(mu_out.contains(r#"<w14:checked w14:val="0"/>"#));
    assert!(mu_out.contains("☑OptionB"));
}

#[test]
fn sdt_block_table_empty_content_plchdr_citation_nested_newlines_checkbox_and_rpr_change() {
    // 1. Block SDT containing <w:p> + <w:tbl> and empty non-self-closing <w:sdtContent></w:sdtContent>
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body>"#,
        r#"<w:sdt><w:sdtPr><w:alias w:val="BlockWithTbl"/><w:id w:val="1"/><w:showingPlcHdr/><w:richText/></w:sdtPr>"#,
        r#"<w:sdtContent><w:p><w:r><w:t>Intro</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>CellKeep</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:sdtContent></w:sdt>"#,
        r#"<w:sdt><w:sdtPr><w:alias w:val="EmptyBlock"/><w:id w:val="2"/><w:richText/></w:sdtPr><w:sdtContent></w:sdtContent></w:sdt>"#,
        r#"<w:sdt><w:sdtPr><w:alias w:val="OuterNested"/><w:id w:val="3"/><w:richText/></w:sdtPr><w:sdtContent><w:sdt><w:sdtPr><w:id w:val="4"/></w:sdtPr><w:sdtContent><w:p><w:r><w:t>Line1</w:t></w:r></w:p><w:p><w:r><w:t>Line2</w:t></w:r></w:p></w:sdtContent></w:sdt></w:sdtContent></w:sdt>"#,
        r#"<w:p><w:sdt><w:sdtPr><w:id w:val="5"/><w:citation/></w:sdtPr><w:sdtContent><w:r><w:t>(Doe, 2025)</w:t></w:r></w:sdtContent></w:sdt></w:p>"#,
        r#"<w:sdt><w:sdtPr><w:id w:val="6"/><w:bibliography/></w:sdtPr><w:sdtContent><w:p><w:r><w:t>References</w:t></w:r></w:p></w:sdtContent></w:sdt>"#,
        r#"<w:p><w:sdt><w:sdtPr><w:alias w:val="Agree"/><w:id w:val="7"/><w14:checkbox><w14:checked w14:val="0"></w14:checked></w14:checkbox></w:sdtPr><w:sdtContent><w:r><w:t>☐</w:t></w:r></w:sdtContent></w:sdt></w:p>"#,
        r#"<w:p><w:sdt><w:sdtPr><w:alias w:val="TrackedRpr"/><w:id w:val="8"/><w:text/></w:sdtPr><w:sdtContent><w:r><w:rPr><w:rFonts w:ascii="Georgia"/><w:rPrChange w:id="10" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:rPr><w:b/></w:rPr></w:rPrChange></w:rPr><w:t>OldRpr</w:t></w:r></w:sdtContent></w:sdt></w:p>"#,
        r#"</w:body></w:document>"#,
    );

    let list = sdt_list(doc).unwrap();
    assert_eq!(list.len(), 8);
    assert_eq!(list[4].kind, SdtKind::Citation);
    assert_eq!(list[5].kind, SdtKind::Citation);

    // Nested SDT preserves \n between Line1 and Line2 on outer SDT
    let outer_detail = sdt_get(doc, &SdtSelector::Id("3".to_string())).unwrap();
    assert_eq!(outer_detail.text, "Line1\nLine2");

    // Native <w:citation/> and <w:bibliography/> protected without force
    assert!(sdt_set(doc, &SdtSelector::Id("5".to_string()), "X", false).is_err());
    assert!(sdt_set(doc, &SdtSelector::Id("6".to_string()), "X", false).is_err());

    // Block SDT with <w:p> + <w:tbl> preserves <w:tbl> and removes <w:showingPlcHdr/>
    let (u1, _) = sdt_set(
        doc,
        &SdtSelector::Id("1".to_string()),
        "UpdatedIntro",
        false,
    )
    .unwrap();
    verify_well_formed_xml(&u1).unwrap();
    assert!(u1.contains("UpdatedIntro"));
    assert!(u1.contains("CellKeep"));
    assert!(!u1.contains("<w:showingPlcHdr"));

    // Empty non-self-closing block <w:sdtContent></w:sdtContent> wraps text in <w:p>
    let (u2, _) = sdt_set(&u1, &SdtSelector::Id("2".to_string()), "BlockLine", false).unwrap();
    verify_well_formed_xml(&u2).unwrap();
    assert!(u2.contains("<w:sdtContent><w:p><w:r>"));
    assert!(u2.contains("<w:t>BlockLine</w:t></w:r></w:p></w:sdtContent>"));

    // Checkbox SDT toggles <w14:checked> to 1 and back to 0
    let (u3, _) = sdt_set(&u2, &SdtSelector::Id("7".to_string()), "true", false).unwrap();
    verify_well_formed_xml(&u3).unwrap();
    assert!(u3.contains(r#"<w14:checked w14:val="1"/>"#));
    assert!(u3.contains("☒"));
    let (u3_off, _) = sdt_set(&u3, &SdtSelector::Id("7".to_string()), "false", false).unwrap();
    verify_well_formed_xml(&u3_off).unwrap();
    assert!(u3_off.contains(r#"<w14:checked w14:val="0"/>"#));
    assert!(u3_off.contains("☐"));

    // <w:rPrChange> depth tracking preserves outer Georgia font
    let (u4, _) = sdt_set(&u3_off, &SdtSelector::Id("8".to_string()), "NewRpr", false).unwrap();
    verify_well_formed_xml(&u4).unwrap();
    assert!(u4.contains(r#"w:ascii="Georgia""#));
    assert!(u4.contains("<w:t>NewRpr</w:t>"));

    // Block SDT containing <w:p> + nested <w:sdt> + <w:p> preserves nested <w:sdt>,
    // block SDT containing only <w:tbl> preserves <w:tbl>, and empty "" keeps <w:showingPlcHdr/>
    let extra_sdt_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:sdt><w:sdtPr><w:id w:val="20"/><w:showingPlcHdr/><w:richText/></w:sdtPr>"#,
        r#"<w:sdtContent><w:p><w:r><w:t>Lead</w:t></w:r></w:p><w:sdt><w:sdtPr><w:id w:val="21"/></w:sdtPr><w:sdtContent><w:p><w:r><w:t>KeepNested</w:t></w:r></w:p><w:p><w:r><w:br/><w:t>AfterBr</w:t></w:r></w:p></w:sdtContent></w:sdt><w:p><w:r><w:t>Tail</w:t></w:r></w:p></w:sdtContent></w:sdt>"#,
        r#"<w:sdt><w:sdtPr><w:id w:val="22"/><w:richText/></w:sdtPr><w:sdtContent><w:tbl><w:tr><w:tc><w:p><w:r><w:t>OnlyTblCell</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:sdtContent></w:sdt>"#,
        r#"</w:body></w:document>"#,
    );
    let d20 = sdt_get(extra_sdt_doc, &SdtSelector::Id("20".to_string())).unwrap();
    assert!(d20.text.contains("KeepNested\n\nAfterBr") || d20.text.contains("KeepNested\nAfterBr"));

    let (e1, _) = sdt_set(extra_sdt_doc, &SdtSelector::Id("20".to_string()), "", false).unwrap();
    verify_well_formed_xml(&e1).unwrap();
    assert!(e1.contains("<w:showingPlcHdr/>"));
    assert!(e1.contains("KeepNested"));

    let (e2, _) = sdt_set(&e1, &SdtSelector::Id("22".to_string()), "HeaderNote", false).unwrap();
    verify_well_formed_xml(&e2).unwrap();
    assert!(e2.contains("HeaderNote"));
    assert!(e2.contains("OnlyTblCell"));

    // Structural cell-level and row-level <w:sdt> must refuse plain-text overwrite instead of destroying <w:tc>/<w:tr>
    let cell_sdt_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl><w:tr>"#,
        r#"<w:sdt><w:sdtPr><w:id w:val="30"/></w:sdtPr><w:sdtContent><w:tc><w:p><w:r><w:t>CellSDT</w:t></w:r></w:p></w:tc></w:sdtContent></w:sdt>"#,
        r#"</w:tr></w:tbl></w:body></w:document>"#,
    );
    assert!(sdt_set(cell_sdt_doc, &SdtSelector::Id("30".to_string()), "X", false).is_err());

    let row_sdt_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
        r#"<w:sdt><w:sdtPr><w:id w:val="31"/></w:sdtPr><w:sdtContent><w:tr><w:tc><w:p><w:r><w:t>RowSDT</w:t></w:r></w:p></w:tc></w:tr></w:sdtContent></w:sdt>"#,
        r#"</w:tbl></w:body></w:document>"#,
    );
    assert!(sdt_set(row_sdt_doc, &SdtSelector::Id("31".to_string()), "X", false).is_err());
}

#[test]
fn template_val0_empty_array_nested_table_and_tr_paraid_and_rev_bm_id_reminting() {
    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body>"#,
        // 1. w:val="0" bold/italic/vertAlign override
        r#"<w:p><w:r><w:rPr><w:b w:val="0"/><w:i w:val="0"/><w:vertAlign w:val="baseline"/></w:rPr><w:t>{{styled}}</w:t></w:r></w:p>"#,
        // 2. Empty array 1-row table must not leave zero-row <w:tbl>
        r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>{{#empty_items}}{{name}}{{/empty_items}}</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        // 3. Outer array row containing nested <w:tbl> + revisions/bookmarks/w14:paraId on <w:tr>
        r#"<w:tbl>"#,
        r#"<w:tr w14:paraId="AAAA0001"><w:tc>"#,
        r#"<w:p w14:paraId="AAAA0002"><w:bookmarkStart w:id="10" w:name="bm_row"/><w:ins w:id="20" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>{{#rows}}{{title}}</w:t></w:r></w:ins><w:bookmarkEnd w:id="10"/></w:p>"#,
        r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>{{#sub}}{{val}}{{/sub}}</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        r#"<w:p><w:r><w:t>{{/rows}}</w:t></w:r></w:p>"#,
        r#"</w:tc></w:tr>"#,
        r#"</w:tbl>"#,
        r#"</w:body></w:document>"#,
    );

    let mut data_map = BTreeMap::new();
    data_map.insert(
        "styled".to_string(),
        TemplateValue::String("**Bold** *Ital* ^Sup^".to_string()),
    );
    data_map.insert("empty_items".to_string(), TemplateValue::Array(vec![]));

    let mut row1 = BTreeMap::new();
    row1.insert("title".to_string(), TemplateValue::String("R1".to_string()));
    let mut sub1 = BTreeMap::new();
    sub1.insert("val".to_string(), TemplateValue::String("S1".to_string()));
    row1.insert(
        "sub".to_string(),
        TemplateValue::Array(vec![TemplateValue::Object(sub1)]),
    );

    let mut row2 = BTreeMap::new();
    row2.insert("title".to_string(), TemplateValue::String("R2".to_string()));
    let mut sub2 = BTreeMap::new();
    sub2.insert("val".to_string(), TemplateValue::String("S2".to_string()));
    row2.insert(
        "sub".to_string(),
        TemplateValue::Array(vec![TemplateValue::Object(sub2)]),
    );

    data_map.insert(
        "rows".to_string(),
        TemplateValue::Array(vec![
            TemplateValue::Object(row1),
            TemplateValue::Object(row2),
        ]),
    );

    let opts = TemplateFillOptions {
        strict: true,
        rich: true,
        ..Default::default()
    };
    let (modified, rep) = fill_templates_in_parts(
        &[("word/document.xml", doc)],
        &TemplateValue::Object(data_map),
        &opts,
    )
    .unwrap();
    let updated = &modified[0].1;
    verify_well_formed_xml(updated).unwrap();
    assert_eq!(rep.rows_removed, 1);

    // 1. w:val="0" overridden on each formatted run
    assert!(updated.contains(
        "<w:b/><w:bCs/><w:i w:val=\"0\"/><w:vertAlign w:val=\"baseline\"/></w:rPr><w:t>Bold</w:t>"
    ));
    assert!(updated.contains(
        "<w:b w:val=\"0\"/><w:i/><w:iCs/><w:vertAlign w:val=\"baseline\"/></w:rPr><w:t>Ital</w:t>"
    ));
    assert!(updated.contains("<w:b w:val=\"0\"/><w:i w:val=\"0\"/><w:vertAlign w:val=\"superscript\"/></w:rPr><w:t>Sup</w:t>"));

    // 2. No zero-row <w:tbl>
    let idx = DocumentIndex::parse(updated).unwrap();
    for t in &idx.tables {
        assert!(t.rows > 0, "found zero-row table in {updated}");
    }
    let outer_rows = parse_table_structure(updated, idx.tables[0].span).unwrap();
    assert_eq!(outer_rows.len(), 2);

    // 3. Cloned row re-minted <w:tr w14:paraId>, revision w:id="20", and bookmark w:id="10"
    assert_eq!(updated.matches(r#"w14:paraId="AAAA0001""#).count(), 1);
    assert_eq!(updated.matches(r#"w14:paraId="AAAA0002""#).count(), 1);
    assert_eq!(updated.matches(r#"<w:ins w:id="20""#).count(), 1);
    assert_eq!(updated.matches(r#"<w:bookmarkStart w:id="10""#).count(), 1);
    assert_eq!(updated.matches(r#"<w:bookmarkEnd w:id="10""#).count(), 1);
    // Cloned bookmarkStart and bookmarkEnd share a fresh paired w:id
    let bm_start_ids: BTreeSet<&str> = updated
        .match_indices(r#"<w:bookmarkStart w:id=""#)
        .filter_map(|(pos, _)| {
            let rest = &updated[pos + r#"<w:bookmarkStart w:id=""#.len()..];
            rest.split('"').next()
        })
        .collect();
    let bm_end_ids: BTreeSet<&str> = updated
        .match_indices(r#"<w:bookmarkEnd w:id=""#)
        .filter_map(|(pos, _)| {
            let rest = &updated[pos + r#"<w:bookmarkEnd w:id=""#.len()..];
            rest.split('"').next()
        })
        .collect();
    assert_eq!(bm_start_ids.len(), 2);
    assert_eq!(bm_start_ids, bm_end_ids);

    // 4. Empty array on nested <w:tbl> inside <w:tc> with no sibling <w:p> replaces with <w:p/>
    let nested_empty_doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:tbl><w:tr><w:tc><w:tbl><w:tr><w:tc><w:p><w:r><w:t>{{#none}}{{x}}{{/none}}</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:tc></w:tr></w:tbl>"#,
        r#"</w:body></w:document>"#,
    );
    let mut empty_map = BTreeMap::new();
    empty_map.insert("none".to_string(), TemplateValue::Array(vec![]));
    let (mod_ne, _) = fill_templates_in_parts(
        &[("word/document.xml", nested_empty_doc)],
        &TemplateValue::Object(empty_map),
        &TemplateFillOptions::default(),
    )
    .unwrap();
    verify_well_formed_xml(&mod_ne[0].1).unwrap();
    assert!(mod_ne[0].1.contains("<w:tc><w:p/></w:tc>"));
}

#[test]
fn chart_multilvl_scatter_x_single_cell_quoted_workbook_amp_zero_series_autotitle_prefix() {
    // Part A: multiLvlStrRef + quoted '[1]R&amp;D'! + single-cell Sheet1!$B$2 + autoTitleDeleted paired/self-closing
    let mut pkg = MemPkg::new();
    pkg.insert_str(
        "word/document.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">"#,
            r#"<w:body><w:p><w:r><w:drawing><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart r:id="rId1"/></a:graphicData></a:graphic></w:drawing></w:r></w:p></w:body></w:document>"#,
        ),
    );
    pkg.insert_str(
        "word/_rels/document.xml.rels",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart" Target="charts/chart1.xml"/></Relationships>"#,
    );
    pkg.insert_str(
        "word/charts/_rels/chart1.xml.rels",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/package" Target="../embeddings/book.xlsx"/></Relationships>"#,
    );
    pkg.insert_str(
        "word/charts/chart1.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">"#,
            r#"<c:chart><c:autoTitleDeleted/><c:plotArea><c:barChart><c:ser><c:idx val="0"/><c:order val="0"/>"#,
            r#"<c:cat><c:multiLvlStrRef><c:f>'[1]R&amp;D'!$A$2:$A$3</c:f><c:multiLvlStrCache><c:ptCount val="2"/><c:lvl><c:pt idx="0"><c:v>Q1</c:v></c:pt><c:pt idx="1"><c:v>Q2</c:v></c:pt></c:lvl></c:multiLvlStrCache></c:multiLvlStrRef></c:cat>"#,
            r#"<c:val><c:numRef><c:f>'[1]R&amp;D'!$B$2</c:f><c:numCache><c:ptCount val="1"/><c:pt idx="0"><c:v>10</c:v></c:pt></c:numCache></c:numRef></c:val>"#,
            r#"</c:ser></c:barChart></c:plotArea></c:chart></c:chartSpace>"#,
        ),
    );
    let mut xlsx_parts = BTreeMap::new();
    xlsx_parts.insert(
        "xl/workbook.xml".to_string(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Other" sheetId="1" r:id="rId1"/><sheet name="R&amp;D" sheetId="2" r:id="rId2"/></sheets></workbook>"#.to_string(),
    );
    xlsx_parts.insert(
        "xl/_rels/workbook.xml.rels".to_string(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#.to_string(),
    );
    xlsx_parts.insert(
        "xl/worksheets/sheet1.xml".to_string(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c></row></sheetData></worksheet>"#.to_string(),
    );
    xlsx_parts.insert(
        "xl/worksheets/sheet2.xml".to_string(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="2" customAttr="A&amp;B"><c r="A2" t="s"><v>0</v></c><c r="B2" s="1"><v>10</v></c></row></sheetData></worksheet>"#.to_string(),
    );
    pkg.set_part_bytes(
        "word/embeddings/book.xlsx",
        MemXlsx { parts: xlsx_parts }.encode(),
    );

    let rep = update_chart_data(
        &mut pkg,
        "0",
        &ChartUpdateSpec {
            title: Some("R&D Output".to_string()),
            categories: Some(vec!["Q1".to_string(), "Q2".to_string(), "Q3".to_string()]),
            values: Some(vec![10.0, 20.0, 30.0]),
            ..Default::default()
        },
        |bytes| Ok(Box::new(MemXlsx::decode(bytes)?)),
    )
    .unwrap();
    assert_eq!(
        rep.xlsx_sheet_path.as_deref(),
        Some("xl/worksheets/sheet2.xml")
    );

    let chart_out = pkg.read_part_string("word/charts/chart1.xml").unwrap();
    verify_well_formed_xml(&chart_out).unwrap();
    assert!(chart_out.contains("<c:autoTitleDeleted val=\"0\"/>"));
    assert!(chart_out.contains("<c:multiLvlStrCache>"));
    assert!(!chart_out.contains("<c:multiLvlStrRef><c:f>'[1]R&amp;D'!$A$2:$A$4</c:f><c:strCache>"));
    assert!(chart_out.contains("'[1]R&amp;D'!$B$2:$B$4"));

    let xlsx_out =
        MemXlsx::decode(&pkg.read_part_bytes("word/embeddings/book.xlsx").unwrap()).unwrap();
    let sheet2 = xlsx_out
        .read_part_string("xl/worksheets/sheet2.xml")
        .unwrap();
    assert!(sheet2.contains(r#"customAttr="A&amp;B""#));
    assert!(!sheet2.contains("&amp;amp;"));
    assert!(sheet2.contains(r#"<c r="B4"><v>30</v></c>"#));

    // Part B: 0-series --title + non-c: prefix (c15:chartSpace) + paired autoTitleDeleted
    let mut pkg0 = MemPkg::new();
    pkg0.insert_str(
        "word/charts/chart1.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<c15:chartSpace xmlns:c15="http://schemas.openxmlformats.org/drawingml/2006/chart">"#,
            r#"<c15:chart><c15:autoTitleDeleted val="1"></c15:autoTitleDeleted><c15:plotArea><c15:barChart/></c15:plotArea></c15:chart>"#,
            r#"</c15:chartSpace>"#,
        ),
    );
    let rep0 = update_chart_data(
        &mut pkg0,
        "0",
        &ChartUpdateSpec {
            title: Some("Zero Series Title".to_string()),
            ..Default::default()
        },
        |_| unreachable!(),
    )
    .unwrap();
    assert!(rep0.title_updated);
    let c0_xml = pkg0.read_part_string("word/charts/chart1.xml").unwrap();
    verify_well_formed_xml(&c0_xml).unwrap();
    assert!(c0_xml.contains("xmlns:a="));
    assert!(c0_xml.contains(r#"<c15:autoTitleDeleted val="0"/>"#));
    assert!(c0_xml.contains("Zero Series Title"));

    // Part C: scatterChart numeric X-axis writes numeric .xlsx cells + missing xVal/yVal emits xVal/yVal
    let mut pkg_sc = MemPkg::new();
    pkg_sc.insert_str(
        "word/charts/_rels/chart1.xml.rels",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/package" Target="../embeddings/sc.xlsx"/></Relationships>"#,
    );
    pkg_sc.insert_str(
        "word/charts/chart1.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart">"#,
            r#"<c:chart><c:plotArea><c:scatterChart><c:ser><c:idx val="0"/><c:order val="0"/>"#,
            r#"<c:xVal><c:numRef><c:f>Sheet1!$A$2:$A$3</c:f><c:numCache><c:ptCount val="2"/><c:pt idx="0"><c:v>1</c:v></c:pt><c:pt idx="1"><c:v>2</c:v></c:pt></c:numCache></c:numRef></c:xVal>"#,
            r#"<c:yVal><c:numRef><c:f>Sheet1!$B$2:$B$3</c:f><c:numCache><c:ptCount val="2"/><c:pt idx="0"><c:v>10</c:v></c:pt><c:pt idx="1"><c:v>20</c:v></c:pt></c:numCache></c:numRef></c:yVal>"#,
            r#"</c:ser><c:ser><c:idx val="1"/><c:order val="1"/></c:ser></c:scatterChart></c:plotArea></c:chart></c:chartSpace>"#,
        ),
    );
    let mut sc_xlsx = BTreeMap::new();
    sc_xlsx.insert(
        "xl/worksheets/sheet1.xml".to_string(),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="2"><c r="A2"><v>1</v></c><c r="B2"><v>10</v></c></row><row r="3"><c r="A3"><v>2</v></c><c r="B3"><v>20</v></c></row></sheetData></worksheet>"#.to_string(),
    );
    pkg_sc.set_part_bytes(
        "word/embeddings/sc.xlsx",
        MemXlsx { parts: sc_xlsx }.encode(),
    );

    update_chart_data(
        &mut pkg_sc,
        "0",
        &ChartUpdateSpec {
            series: Some(0),
            categories: Some(vec!["1.5".to_string(), "2.5".to_string()]),
            values: Some(vec![15.0, 25.0]),
            ..Default::default()
        },
        |bytes| Ok(Box::new(MemXlsx::decode(bytes)?)),
    )
    .unwrap();
    let sc_sheet = MemXlsx::decode(&pkg_sc.read_part_bytes("word/embeddings/sc.xlsx").unwrap())
        .unwrap()
        .read_part_string("xl/worksheets/sheet1.xml")
        .unwrap();
    assert!(sc_sheet.contains(r#"<c r="A2"><v>1.5</v></c>"#));
    assert!(!sc_sheet.contains(r#"<c r="A2" t="inlineStr">"#));

    update_chart_data(
        &mut pkg_sc,
        "0",
        &ChartUpdateSpec {
            series: Some(1),
            categories: Some(vec!["3.5".to_string()]),
            values: Some(vec![35.0]),
            ..Default::default()
        },
        |bytes| Ok(Box::new(MemXlsx::decode(bytes)?)),
    )
    .unwrap();
    let sc_xml = pkg_sc.read_part_string("word/charts/chart1.xml").unwrap();
    verify_well_formed_xml(&sc_xml).unwrap();
    assert!(!sc_xml.contains("<c:cat>"));
    assert!(!sc_xml.contains("<c:val>"));
    assert_eq!(
        inspect_chart(&pkg_sc, "0").unwrap().series[1].values,
        vec![35.0]
    );

    // Part D: combo chart mixing barChart + scatterChart preserves <c:cat>/<c:val> vs <c:xVal>/<c:yVal>
    let mut pkg_combo = MemPkg::new();
    pkg_combo.insert_str(
        "word/charts/chart1.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart">"#,
            r#"<c:chart><c:plotArea>"#,
            r#"<c:barChart><c:ser><c:idx val="0"/><c:order val="0"/></c:ser></c:barChart>"#,
            r#"<c:scatterChart><c:ser><c:idx val="1"/><c:order val="1"/></c:ser></c:scatterChart>"#,
            r#"</c:plotArea></c:chart></c:chartSpace>"#,
        ),
    );
    update_chart_data(
        &mut pkg_combo,
        "0",
        &ChartUpdateSpec {
            series: Some(0),
            categories: Some(vec!["A".to_string()]),
            values: Some(vec![10.0]),
            ..Default::default()
        },
        |_| unreachable!(),
    )
    .unwrap();
    update_chart_data(
        &mut pkg_combo,
        "0",
        &ChartUpdateSpec {
            series: Some(1),
            categories: Some(vec!["2.0".to_string()]),
            values: Some(vec![20.0]),
            ..Default::default()
        },
        |_| unreachable!(),
    )
    .unwrap();
    let combo_xml = pkg_combo
        .read_part_string("word/charts/chart1.xml")
        .unwrap();
    verify_well_formed_xml(&combo_xml).unwrap();
    assert!(combo_xml.contains("<c:barChart><c:ser><c:idx val=\"0\"/><c:order val=\"0\"/><c:cat>"));
    assert!(
        combo_xml.contains("<c:scatterChart><c:ser><c:idx val=\"1\"/><c:order val=\"1\"/><c:xVal>")
    );
}

#[test]
fn figure_isolates_nested_textbox_skips_w_del_and_external_media_rels() {
    let mut png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
    png_bytes.extend_from_slice(&2400u32.to_be_bytes());
    png_bytes.extend_from_slice(&1200u32.to_be_bytes());
    png_bytes.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);

    let doc = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
        // 1. Wide outer textbox drawing (7_200_000 EMU) containing nested image drawing (6_500_000 EMU)
        r#"<w:p><w:r><w:drawing><wp:anchor><wp:extent cx="7200000" cy="3600000"/><wp:docPr id="1" name="OuterBox" descr="Box"/><a:graphic><a:graphicData><wps:wsp><wps:spPr><a:xfrm><a:ext cx="7200000" cy="3600000"/></a:xfrm></wps:spPr><wps:txbx><w:txbxContent>"#,
        r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="6500000" cy="3250000"/><wp:docPr id="2" name="InnerImg" descr="Inner"/><a:graphic><a:graphicData><pic:pic><pic:blipFill><a:blip r:embed="rId1"/></pic:blipFill><pic:spPr><a:xfrm><a:ext cx="6500000" cy="3250000"/></a:xfrm></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
        r#"</w:txbxContent></wps:txbx></wps:wsp></a:graphicData></a:graphic></wp:anchor></w:drawing></w:r></w:p>"#,
        // 2. Tracked-deleted drawing inside <w:del> must be skipped
        r#"<w:p><w:del w:id="9" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:drawing><wp:inline><wp:extent cx="8000000" cy="4000000"/><wp:docPr id="3" name="DeletedFig"/><a:graphic><a:graphicData><pic:pic><pic:blipFill><a:blip r:embed="rId99"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:del></w:p>"#,
        // 3. External linked image relationship must not trigger FIG_MISSING_MEDIA
        r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="1800000" cy="900000"/><wp:docPr id="4" name="ExternalFig" descr="Remote"/><a:graphic><a:graphicData><pic:pic><pic:blipFill><a:blip r:embed="rId2"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
        r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>"#,
        r#"</w:body></w:document>"#,
    );
    let rels = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
        r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/inner.png"/>"#,
        r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="https://example.com/plot.png" TargetMode="External"/>"#,
        r#"</Relationships>"#,
    );

    let figs = list_figures(doc, Some(rels)).unwrap();
    assert_eq!(figs.len(), 3, "deleted figure must be skipped");
    assert_eq!(figs[0].name.as_deref(), Some("OuterBox"));
    assert_eq!(figs[0].blip_rid, None);
    assert_eq!(figs[0].extent_spans.len(), 2);
    assert_eq!(figs[1].name.as_deref(), Some("InnerImg"));
    assert_eq!(figs[1].blip_rid.as_deref(), Some("rId1"));
    assert_eq!(figs[2].name.as_deref(), Some("ExternalFig"));
    assert_eq!(figs[2].media_target, None);

    let (fixed, fix_rep) = fix_figure_margin_overflows(doc).unwrap();
    verify_well_formed_xml(&fixed).unwrap();
    assert!(fix_rep.modified);

    let audit = audit_figures_with_opts(
        doc,
        Some(rels),
        None,
        None,
        &FigureAuditExtendedOptions::default(),
        |p| (p == "word/media/inner.png").then_some(png_bytes.as_slice()),
        |b| format!("len:{}", b.len()),
    )
    .unwrap();
    assert!(!audit.figures.iter().any(|f| {
        f.issues
            .iter()
            .any(|i| i.code == "FIG_MISSING_MEDIA" || i.code == "FIG_LOW_DPI")
    }));
}
