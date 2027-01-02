use std::fs;
use std::path::Path;

use serde_json::json;
use wordx_cite::zotero_db::{ZoteroSearchFilter, ZoteroSqliteBackend};
use wordx_cite::zotero_import::bib_entry_to_connector_item_with_options;
use wordx_cite::{
    BibEntry, BibExportFormat, CompiledCslStyle, CslCitationInput, CslRemoteSearchOptions,
    ZoteroLiveBuilder, ZoteroPrefsPatch, ensure_zotero_prefs, entry_to_bibtex,
    export_embedded_citations_in_parts, get_csl_style_info, mark_zotero_has_bibliography,
    parse_bibtex, parse_ris, parse_word_sources_xml, read_zotero_prefs, resolve_journal_style,
    search_csl_styles, write_zotero_prefs,
};
use wordx_span::verify_well_formed_xml;

fn temp_dir(tag: &str) -> tempfile_guard::Dir {
    tempfile_guard::Dir::new(tag)
}

fn compile_inline_csl(tag: &str, style_xml: &str) -> CompiledCslStyle {
    let dir = temp_dir(tag);
    let path = dir.path().join("inline.csl");
    fs::write(&path, style_xml).unwrap();
    CompiledCslStyle::from_file_sandboxed(&path, None).unwrap()
}

mod tempfile_guard {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    pub struct Dir(PathBuf);

    impl Dir {
        pub fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(1);
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let p = std::env::temp_dir().join(format!(
                "wordx_it429_{tag}_{}_{nanos}_{seq}",
                std::process::id()
            ));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Dir {
        #[expect(clippy::disallowed_methods, reason = "integration test temp cleanup")]
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[test]
fn bibtex_parens_braces_nested_quotes_and_ris_5byte_er() {
    // 1. @entry(...) with braces containing ')' and nested {"} quotes
    let bib = r#"
@article(k1, title={a)b}, year={2024})
@article{k2, title="Say {"}hi{"} now", year={2024}}
@article(k3, title="paren ) and {"}quote{"} inside", year=2024)
"#;
    let parsed = parse_bibtex(bib).unwrap();
    assert_eq!(parsed.len(), 3);
    assert_eq!(parsed[0].key, "k1");
    assert_eq!(parsed[0].title, "a)b");
    assert_eq!(parsed[0].year, "2024");
    assert_eq!(parsed[1].key, "k2");
    assert_eq!(parsed[1].title, r#"Say "hi" now"#);
    assert_eq!(parsed[2].key, "k3");
    assert_eq!(parsed[2].title, r#"paren ) and "quote" inside"#);

    // 2. 5-byte `ER  -` RIS terminator (no trailing space)
    let ris = "TY  - JOUR\nID  - R1\nAU  - Smith, Alice\nTI  - First Study\nPY  - 2023\nER  -\nStray line after ER\nTY  - JOUR\nID  - R2\nAU  - Jones, Bob\nTI  - Second Study\nPY  - 2024\nER  -";
    let ris_entries = parse_ris(ris).unwrap();
    assert_eq!(ris_entries.len(), 2);
    assert_eq!(ris_entries[0].title, "First Study");
    assert_eq!(ris_entries[1].title, "Second Study");
}

#[test]
fn brace_csl_literal_corporate_authors_only_in_bibtex() {
    let corp_entry = BibEntry {
        key: "FAO2024".to_string(),
        uri: "http://zotero.org/users/1/items/FAO2024".to_string(),
        title: "Global Food Report".to_string(),
        first_author: "Food and Agriculture Organization".to_string(),
        year: "2024".to_string(),
        csl_json: json!({
            "id": "FAO2024",
            "citation-key": "FAO2024",
            "type": "report",
            "title": "Global Food Report",
            "author": [
                { "literal": "Food and Agriculture Organization" },
                { "family": "Smith", "given": "Alice" }
            ],
            "issued": { "date-parts": [[2024]] }
        }),
    };

    // entry_to_bibtex must brace literal corporate authors
    let bib_single = entry_to_bibtex(&corp_entry);
    assert!(
        bib_single.contains("{Food and Agriculture Organization}"),
        "expected braced corporate author in: {bib_single}"
    );
    let reparsed_single = parse_bibtex(&entry_to_bibtex(&corp_entry)).unwrap();
    assert_eq!(
        reparsed_single[0].csl_json["author"],
        json!([
            { "literal": "Food and Agriculture Organization" },
            { "family": "Smith", "given": "Alice" }
        ])
    );

    // export_embedded_citations_in_parts: BibTeX braces literal, RIS does NOT brace literal
    let zf = ZoteroLiveBuilder::build_field_xml("c1", &[corp_entry], "1", true).unwrap();
    let doc = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{zf}</w:p></w:body></w:document>"#
    );
    let bib_rep =
        export_embedded_citations_in_parts(&[("word/document.xml", &doc)], BibExportFormat::Bibtex)
            .unwrap();
    assert!(
        bib_rep
            .content
            .contains("{Food and Agriculture Organization}"),
        "expected braced corporate author in BibTeX export: {}",
        bib_rep.content
    );
    let bib_roundtrip = parse_bibtex(&bib_rep.content).unwrap();
    assert_eq!(
        bib_roundtrip[0].csl_json["author"][0],
        json!({ "literal": "Food and Agriculture Organization" })
    );

    let ris_rep =
        export_embedded_citations_in_parts(&[("word/document.xml", &doc)], BibExportFormat::Ris)
            .unwrap();
    assert!(
        ris_rep
            .content
            .contains("AU  - Food and Agriculture Organization\n"),
        "expected unbraced corporate author in RIS export: {}",
        ris_rep.content
    );
    assert!(
        !ris_rep
            .content
            .contains("{Food and Agriculture Organization}"),
        "RIS must NOT brace corporate author: {}",
        ris_rep.content
    );

    // Corporate literal containing braces survives BibTeX export -> parse_bibtex round-trip
    let braced_corp = BibEntry {
        key: "ClimateLab2025".to_string(),
        uri: "http://zotero.org/users/1/items/ClimateLab2025".to_string(),
        title: "Modeling Note".to_string(),
        first_author: "Center for {Climate} Research".to_string(),
        year: "2025".to_string(),
        csl_json: json!({
            "id": "ClimateLab2025",
            "citation-key": "ClimateLab2025",
            "type": "report",
            "title": "Modeling Note",
            "author": [{ "literal": "Center for {Climate} Research" }],
            "issued": { "date-parts": [[2025]] }
        }),
    };
    let zf2 = ZoteroLiveBuilder::build_field_xml("c2", &[braced_corp], "1", true).unwrap();
    let doc2 = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{zf2}</w:p></w:body></w:document>"#
    );
    let bib_braced = export_embedded_citations_in_parts(
        &[("word/document.xml", &doc2)],
        BibExportFormat::Bibtex,
    )
    .unwrap();
    let parsed_braced = parse_bibtex(&bib_braced.content).unwrap();
    assert_eq!(
        parsed_braced[0].csl_json["author"][0],
        json!({ "literal": "Center for {Climate} Research" })
    );
}

#[test]
fn custom_props_has_bib_prefixed_properties_empty_and_single_quotes() {
    // 1. Replace existing hasBibliography ("false", "no", '0') without appending duplicates
    for val in [
        r#"hasBibliography="false""#,
        r#"hasBibliography="no""#,
        "hasBibliography='0'",
    ] {
        let custom = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">"#,
                r#"<property fmtid="{{D5CDD505-2E9C-101B-9397-08002B2CF9AE}}" pid="2" name="ZOTERO_PREF_1"><vt:lpwstr>&lt;data data-version="3" zotero-version="7.0"&gt;&lt;style id="http://www.zotero.org/styles/nature" {}/&gt;&lt;/data&gt;</vt:lpwstr></property>"#,
                r#"</Properties>"#
            ),
            val
        );
        let (updated, changed) = mark_zotero_has_bibliography(Some(&custom), None, "s1").unwrap();
        assert!(changed, "expected changed for {val}");
        verify_well_formed_xml(&updated).unwrap();
        let prefs = read_zotero_prefs(Some(&updated)).unwrap().unwrap();
        assert_eq!(prefs.has_bibliography, Some(true));
        assert_eq!(
            prefs.raw_xml.matches("hasBibliography").count(),
            1,
            "duplicate hasBibliography in: {}",
            prefs.raw_xml
        );
    }

    // 2. Namespace-prefixed </cp:Properties>, single-quoted name='ZOTERO_PREF_1', and empty <property/>
    let prefixed_single_quote = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<cp:Properties xmlns:cp="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">"#,
        r#"<cp:property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name='ZOTERO_PREF_1'><vt:lpwstr>&lt;data data-version="3" zotero-version="7.0"&gt;&lt;style id="http://www.zotero.org/styles/nature" hasBibliography="0"/&gt;&lt;/data&gt;</vt:lpwstr></cp:property>"#,
        r#"<cp:property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="3" name='ZOTERO_PREF_2'/>"#,
        r#"<cp:property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="4" name='OtherProp'><vt:lpwstr>keep</vt:lpwstr></cp:property>"#,
        r#"</cp:Properties>"#,
    );

    let (ensured, e_changed) =
        ensure_zotero_prefs(Some(prefixed_single_quote), Some("apa"), "s2").unwrap();
    assert!(!e_changed, "must detect single-quoted name='ZOTERO_PREF_1'");
    assert_eq!(ensured, prefixed_single_quote);

    let (marked, m_changed) =
        mark_zotero_has_bibliography(Some(prefixed_single_quote), None, "s2").unwrap();
    assert!(m_changed);
    verify_well_formed_xml(&marked).unwrap();
    assert!(marked.contains("OtherProp"));
    assert!(marked.contains("</cp:Properties>"));
    let prefs_after = read_zotero_prefs(Some(&marked)).unwrap().unwrap();
    assert_eq!(prefs_after.has_bibliography, Some(true));
    assert_eq!(prefs_after.chunk_count, 1);

    // 3. write_zotero_prefs on namespace-prefixed custom.xml without ZOTERO_PREF_1
    let prefixed_no_zotero = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<cp:Properties xmlns:cp="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">"#,
        r#"<cp:property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="5" name="KeepMe"><vt:lpwstr>yes</vt:lpwstr></cp:property>"#,
        r#"</cp:Properties>"#,
    );
    let patch = ZoteroPrefsPatch {
        style_id: Some("apa".to_string()),
        has_bibliography: Some(true),
        ..Default::default()
    };
    let (written, w_prefs, w_changed) =
        write_zotero_prefs(Some(prefixed_no_zotero), &patch, "s3").unwrap();
    assert!(w_changed);
    verify_well_formed_xml(&written).unwrap();
    assert!(written.contains("KeepMe"));
    assert!(written.contains("</cp:Properties>"));
    assert_eq!(w_prefs.has_bibliography, Some(true));

    // 4. Empty <property name="ZOTERO_PREF_1"/> only -> write_zotero_prefs recovers cleanly
    let empty_only = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">"#,
        r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name='ZOTERO_PREF_1'/>"#,
        r#"</Properties>"#,
    );
    let (repaired, rep_prefs, rep_changed) =
        write_zotero_prefs(Some(empty_only), &patch, "s4").unwrap();
    assert!(rep_changed);
    verify_well_formed_xml(&repaired).unwrap();
    assert_eq!(rep_prefs.has_bibliography, Some(true));

    // 5. Self-closing <cp:Properties .../> without xmlns:vt injects xmlns:vt and expands cleanly
    let self_closing_no_vt = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<cp:Properties xmlns:cp="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties"/>"#,
    );
    let (expanded_sc, sc_changed) =
        mark_zotero_has_bibliography(Some(self_closing_no_vt), Some("apa"), "s5").unwrap();
    assert!(sc_changed);
    verify_well_formed_xml(&expanded_sc).unwrap();
    assert!(expanded_sc.contains(
        r#"xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes""#
    ));
    assert!(expanded_sc.contains("</cp:Properties>"));
    let sc_prefs = read_zotero_prefs(Some(&expanded_sc)).unwrap().unwrap();
    assert_eq!(sc_prefs.has_bibliography, Some(true));
}

#[test]
fn word_sources_corporate_entities_and_editor_translator_separation() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<b:Sources xmlns:b="http://schemas.openxmlformats.org/officeDocument/2006/bibliography">
  <b:Source>
    <b:Tag>CorpEd2024</b:Tag>
    <b:SourceType>BookSection</b:SourceType>
    <b:Author>
      <b:Author>
        <b:Corporate>Smith &amp; Wesson &lt;Research&gt;</b:Corporate>
      </b:Author>
      <b:Editor>
        <b:NameList>
          <b:Person><b:Last>Jones</b:Last><b:First>Bob</b:First></b:Person>
        </b:NameList>
      </b:Editor>
      <b:Translator>
        <b:NameList>
          <b:Person><b:Last>Li</b:Last><b:First>Ming</b:First></b:Person>
        </b:NameList>
      </b:Translator>
      <b:BookAuthor>
        <b:NameList>
          <b:Person><b:Last>Brown</b:Last><b:First>Carol</b:First></b:Person>
        </b:NameList>
      </b:BookAuthor>
    </b:Author>
    <b:Title>Chapter Title</b:Title>
    <b:BookTitle>Edited Volume</b:BookTitle>
    <b:Year>2024</b:Year>
  </b:Source>
</b:Sources>"#;

    let sources = parse_word_sources_xml(xml).unwrap();
    assert_eq!(sources.len(), 1);
    let src = &sources[0];
    assert_eq!(
        src.corporate_authors,
        vec!["Smith & Wesson <Research>".to_string()]
    );
    assert!(
        src.authors.is_empty(),
        "non-author roles leaked into authors: {:?}",
        src.authors
    );
    let bib = src.to_bib_entry();
    assert_eq!(
        bib.csl_json["author"],
        json!([{ "literal": "Smith & Wesson <Research>" }])
    );
    assert_eq!(
        bib.csl_json["editor"],
        json!([{ "family": "Jones", "given": "Bob" }])
    );
    assert_eq!(
        bib.csl_json["translator"],
        json!([{ "family": "Li", "given": "Ming" }])
    );
}

#[test]
fn csl_engine_nocase_boundaries_and_subsequent_author_substitute() {
    let style_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info><title>SubAuth &amp; Nocase Test</title><id>http://www.zotero.org/styles/subauth-nocase</id></info>
  <macro name="author">
    <names variable="author">
      <name name-as-sort-order="first" sort-separator=", " delimiter=", " and="symbol" initialize-with=". "/>
    </names>
  </macro>
  <citation>
    <layout prefix="(" suffix=")" delimiter="; ">
      <group delimiter=", ">
        <text macro="author"/>
        <date variable="issued"><date-part name="year"/></date>
      </group>
    </layout>
  </citation>
  <bibliography subsequent-author-substitute="———">
    <layout suffix=".">
      <text macro="author" suffix=". "/>
      <text variable="title" text-case="sentence" suffix=". "/>
      <text variable="container-title" text-case="title"/>
    </layout>
  </bibliography>
</style>"#;

    let style = compile_inline_csl("csl_nocase", style_xml);
    let e1 = json!({
        "id": "E1",
        "type": "article-journal",
        "author": [{ "family": "Smith", "given": "Alice" }],
        "title": "<span class=\"nocase\">CMIP6</span> Models in the <span class=\"nocase\">NH</span> Tropics",
        "container-title": "Effects of <span class=\"nocase\">CO2</span> on the Climate",
        "issued": { "date-parts": [[2020]] }
    });
    let e2 = json!({
        "id": "E2",
        "type": "article-journal",
        "author": [{ "family": "Smith", "given": "Alice" }],
        "title": "A Study of Smith, A. and <span class=\"nocase\">ENSO</span> Variability",
        "container-title": "Study of <span class=\"nocase\">DNA</span>",
        "issued": { "date-parts": [[2022]] }
    });
    let e3 = json!({
        "id": "E3",
        "type": "article-journal",
        "author": [{ "family": "Jones", "given": "Bob" }],
        "title": "Smith, A. Revisited",
        "container-title": "Journal of Testing",
        "issued": { "date-parts": [[2023]] }
    });

    let doc = style.render_document(
        &[CslCitationInput {
            items: vec![e1, e2, e3],
            note_index: 0,
        }],
        |v| v["id"].as_str().unwrap_or("").to_string(),
    );

    assert_eq!(doc.bibliography.len(), 3);
    assert_eq!(
        doc.bibliography[0],
        "Smith, A. <span class=\"nocase\">CMIP6</span> models in the <span class=\"nocase\">NH</span> tropics. Effects of <span class=\"nocase\">CO2</span> on the Climate."
    );
    assert_eq!(
        doc.bibliography[1],
        "———. A study of smith, a. and <span class=\"nocase\">ENSO</span> variability. Study of <span class=\"nocase\">DNA</span>."
    );
    assert_eq!(
        doc.bibliography[2],
        "Jones, B. Smith, a. revisited. Journal of Testing."
    );

    // Also test capitalize-first and capitalize-all across <span class="nocase"> boundaries
    let cap_style_xml = style_xml
        .replace(
            r#"<text variable="title" text-case="sentence" suffix=". "/>"#,
            r#"<text variable="title" text-case="capitalize-first" suffix=". "/>"#,
        )
        .replace(
            r#"<text variable="container-title" text-case="title"/>"#,
            r#"<text variable="container-title" text-case="capitalize-all"/>"#,
        );
    let cap_style = compile_inline_csl("csl_cap", &cap_style_xml);
    let cap_item = json!({
        "id": "C1",
        "type": "article-journal",
        "author": [{ "family": "Doe", "given": "Jane" }],
        "title": "<span class=\"nocase\">iOS</span> development guide",
        "container-title": "<span class=\"nocase\">iPhone</span>s and apps",
        "issued": { "date-parts": [[2024]] }
    });
    let cap_doc = cap_style.render_document(
        &[CslCitationInput {
            items: vec![cap_item],
            note_index: 0,
        }],
        |v| v["id"].as_str().unwrap_or("").to_string(),
    );
    assert_eq!(
        cap_doc.bibliography[0],
        "Doe, J. <span class=\"nocase\">iOS</span> development guide. <span class=\"nocase\">iPhone</span>s And Apps."
    );

    // Also verify when title literally contains the exact formatted author substring "Smith, A." (no text-case)
    let plain_style_xml = style_xml.replace(r#" text-case="sentence""#, "");
    let plain_style = compile_inline_csl("csl_plain", &plain_style_xml);
    let p1 = json!({
        "id": "P1",
        "type": "article-journal",
        "author": [{ "family": "Smith", "given": "Alice" }],
        "title": "First Paper",
        "container-title": "Journal One",
        "issued": { "date-parts": [[2020]] }
    });
    let p2 = json!({
        "id": "P2",
        "type": "article-journal",
        "author": [{ "family": "Smith", "given": "Alice" }],
        "title": "Critique of Smith, A. and Others",
        "container-title": "Journal Two",
        "issued": { "date-parts": [[2021]] }
    });
    let p3 = json!({
        "id": "P3",
        "type": "article-journal",
        "author": [{ "family": "Jones", "given": "Bob" }],
        "title": "Reply to Smith, A. Now",
        "container-title": "Journal Three",
        "issued": { "date-parts": [[2022]] }
    });
    let plain_doc = plain_style.render_document(
        &[CslCitationInput {
            items: vec![p1, p2, p3],
            note_index: 0,
        }],
        |v| v["id"].as_str().unwrap_or("").to_string(),
    );
    assert_eq!(
        plain_doc.bibliography[1],
        "———. Critique of Smith, A. and Others. Journal Two."
    );
    assert_eq!(
        plain_doc.bibliography[2],
        "Jones, B. Reply to Smith, A. Now. Journal Three."
    );

    // Multi-variable <names variable="author editor"> + <label> with subsequent-author-substitute
    let multi_style_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info><title>Multi Names Sub</title><id>http://www.zotero.org/styles/multi-names-sub</id></info>
  <citation><layout><text variable="title"/></layout></citation>
  <bibliography subsequent-author-substitute="———">
    <layout suffix=".">
      <names variable="author editor" delimiter="; " suffix=". ">
        <name name-as-sort-order="first" sort-separator=", " initialize-with=". "/>
        <label form="short" prefix=" (" suffix=")"/>
      </names>
      <text variable="title"/>
    </layout>
  </bibliography>
</style>"#;
    let multi_style = compile_inline_csl("csl_multi", multi_style_xml);
    let m1 = json!({
        "id": "M1",
        "type": "book",
        "editor": [{ "family": "Smith", "given": "Alice" }],
        "title": "First Edited Book"
    });
    let m2 = json!({
        "id": "M2",
        "type": "book",
        "editor": [{ "family": "Smith", "given": "Alice" }],
        "title": "Second Edited Book"
    });
    let multi_doc = multi_style.render_document(
        &[CslCitationInput {
            items: vec![m1, m2],
            note_index: 0,
        }],
        |v| v["id"].as_str().unwrap_or("").to_string(),
    );
    assert_eq!(
        multi_doc.bibliography[0],
        "Smith, A. (ed.). First Edited Book."
    );
    assert_eq!(multi_doc.bibliography[1], "——— (ed.). Second Edited Book.");
}

#[test]
fn csl_styles_unicode_case_search_and_resolve() {
    let dir = temp_dir("csl_unicode");
    let styles_dir = dir.path().join("styles");
    fs::create_dir_all(&styles_dir).unwrap();

    fs::write(
        styles_dir.join("électricité-climat.csl"),
        concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="fr-FR">"#,
            r#"<info><title>Électricité et Climat</title><id>https://example.org/styles/électricité-climat</id><category citation-format="author-date"/></info><citation><layout/></citation></style>"#,
        ),
    )
    .unwrap();

    let s_res = search_csl_styles("ÉLECTRICITÉ", Some(&styles_dir)).unwrap();
    assert_eq!(s_res.total_matches, 1);
    assert_eq!(s_res.matches[0].title, "Électricité et Climat");

    let s_low = search_csl_styles("électricité", Some(&styles_dir)).unwrap();
    assert_eq!(s_low.total_matches, 1);

    let r_title = resolve_journal_style("électricité et climat", Some(&styles_dir)).unwrap();
    assert_eq!(r_title.title, "Électricité et Climat");

    let g_info = get_csl_style_info("ÉLECTRICITÉ ET CLIMAT", Some(&styles_dir)).unwrap();
    assert_eq!(g_info.title, "Électricité et Climat");
    let _ = CslRemoteSearchOptions::default();
}

fn create_test_zotero_db(path: &Path) {
    let conn = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_CREATE,
    )
    .unwrap();
    conn.execute_batch(
        "
        CREATE TABLE version (schema TEXT PRIMARY KEY, version INT NOT NULL);
        INSERT INTO version VALUES ('userdata', 120);
        CREATE TABLE settings (setting TEXT NOT NULL, key TEXT NOT NULL, value);
        INSERT INTO settings VALUES ('account', 'userID', 123456);
        CREATE TABLE libraries (libraryID INTEGER PRIMARY KEY, type TEXT NOT NULL);
        INSERT INTO libraries VALUES (1, 'user'), (2, 'group');
        CREATE TABLE groups (groupID INTEGER PRIMARY KEY, libraryID INTEGER NOT NULL UNIQUE, name TEXT NOT NULL);
        INSERT INTO groups VALUES (888, 2, 'Équipe Climat');

        CREATE TABLE itemTypes (itemTypeID INTEGER PRIMARY KEY, typeName TEXT);
        INSERT INTO itemTypes VALUES
            (1, 'journalArticle'),
            (2, 'conferencePaper'),
            (3, 'bookSection'),
            (4, 'attachment'),
            (5, 'note'),
            (6, 'annotation');

        CREATE TABLE items (itemID INTEGER PRIMARY KEY, itemTypeID INT NOT NULL, dateAdded TEXT, dateModified TEXT, libraryID INT NOT NULL, key TEXT NOT NULL);
        INSERT INTO items VALUES
            (1, 2, '2026-01-01', '2026-01-05', 1, 'CONF0001'),
            (2, 3, '2026-01-01', '2026-01-06', 1, 'CHAP0002'),
            (3, 1, '2026-01-01', '2026-01-07', 1, 'HIST0003'),
            (4, 1, '2026-01-01', '2026-01-08', 1, 'DIGITS04'),
            (5, 4, '2026-01-01', '2026-01-09', 1, 'ATT00005'),
            (6, 5, '2026-01-01', '2026-01-10', 1, 'NOTE0006'),
            (7, 6, '2026-01-01', '2026-01-11', 1, 'ANNO0007'),
            (8, 1, '2026-01-01', '2026-01-12', 1, 'SHORT008');

        CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY);
        CREATE TABLE fieldsCombined (fieldID INTEGER PRIMARY KEY, fieldName TEXT);
        INSERT INTO fieldsCombined VALUES
            (1, 'title'), (2, 'date'), (3, 'proceedingsTitle'), (4, 'bookTitle'), (5, 'extra');

        CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY, value);
        INSERT INTO itemDataValues VALUES
            (101, 'Fast Solver'),
            (102, '2024'),
            (103, 'Proceedings of ICML 2024'),
            (201, 'Ocean Chapter'),
            (202, 'Handbook of Climate'),
            (301, 'Principia'),
            (302, 'issued: 1687-07-05\nCitation Key: Müller1687'),
            (401, 'Token Boundary Paper'),
            (402, 'id 12024 ref 91999'),
            (501, 'Attachment PDF'),
            (601, 'Private Note'),
            (701, 'Highlight'),
            (801, 'Short Date Item'),
            (802, '999');

        CREATE TABLE itemData (itemID INT, fieldID INT, valueID INT);
        INSERT INTO itemData VALUES
            (1, 1, 101), (1, 2, 102), (1, 3, 103),
            (2, 1, 201), (2, 2, 102), (2, 4, 202),
            (3, 1, 301), (3, 5, 302),
            (4, 1, 401), (4, 2, 402),
            (5, 1, 501), (6, 1, 601), (7, 1, 701),
            (8, 1, 801), (8, 2, 802);

        CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT);
        INSERT INTO creatorTypes VALUES
            (1, 'author'), (2, 'bookAuthor'), (3, 'contributor'),
            (4, 'reviewedAuthor'), (5, 'seriesEditor'), (6, 'translator');
        CREATE TABLE creators (creatorID INTEGER PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT);
        INSERT INTO creators VALUES
            (1, 'Alice', 'Smith', 0),
            (2, 'Book', 'Authoress', 0),
            (3, 'Helper', 'Contrib', 0),
            (4, 'Rev', 'Target', 0),
            (5, 'Series', 'Chief', 0),
            (6, 'Trans', 'Lator', 0);
        CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);
        INSERT INTO itemCreators VALUES
            (1, 1, 1, 0), (1, 6, 6, 1),
            (2, 1, 1, 0), (2, 2, 2, 1), (2, 3, 3, 2), (2, 4, 4, 3), (2, 5, 5, 4);

        CREATE TABLE collections (collectionID INTEGER PRIMARY KEY, collectionName TEXT NOT NULL, parentCollectionID INTEGER, libraryID INTEGER NOT NULL, key TEXT NOT NULL);
        INSERT INTO collections VALUES (1, 'Électricité', NULL, 1, 'COLELEC1');
        CREATE TABLE collectionItems (collectionID INTEGER NOT NULL, itemID INTEGER NOT NULL);
        INSERT INTO collectionItems VALUES (1, 1);
        ",
    )
    .unwrap();
}

#[test]
fn zotero_db_and_connector_regressions() {
    let dir = temp_dir("zotero_db_connector");
    let db_path = dir.path().join("zotero.sqlite");
    create_test_zotero_db(&db_path);

    let backend = ZoteroSqliteBackend::open(&db_path, "test").unwrap();

    // 1. Exclude attachment/note/annotation in get_by_keys_in_library
    for bad_key in ["ATT00005", "NOTE0006", "ANNO0007"] {
        assert!(
            backend.get_by_keys_in_library(&[bad_key], None).is_err(),
            "expected non-citable key {bad_key} to be rejected"
        );
        assert!(
            backend
                .get_by_keys_in_library(&[bad_key], Some("user"))
                .is_err(),
            "expected non-citable key {bad_key} to be rejected in user library"
        );
    }

    // 2. Non-author creators out of csl["author"]
    let chap = &backend.get_by_keys(&["CHAP0002"]).unwrap()[0];
    let authors = chap.csl_json["author"].as_array().unwrap();
    assert_eq!(authors.len(), 1, "non-author creators leaked: {authors:?}");
    assert_eq!(authors[0]["family"], "Smith");
    assert_eq!(chap.csl_json["container-author"][0]["family"], "Authoress");
    assert_eq!(chap.csl_json["reviewed-author"][0]["family"], "Target");
    assert_eq!(chap.csl_json["collection-editor"][0]["family"], "Chief");

    // 3. proceedingsTitle in assemble_bib_entry and search_entries_in_library
    let conf = &backend.get_by_keys(&["CONF0001"]).unwrap()[0];
    assert_eq!(conf.csl_json["container-title"], "Proceedings of ICML 2024");
    let proc_hits = backend
        .search_entries_in_library("ICML", 10, &ZoteroSearchFilter::default(), None)
        .unwrap();
    assert_eq!(proc_hits.len(), 1);
    assert_eq!(proc_hits[0].key, "CONF0001");

    // 4. Connector item mapping for bookTitle / proceedingsTitle / translator
    let conn_conf = bib_entry_to_connector_item_with_options(conf, &[], false);
    assert_eq!(conn_conf["itemType"], "conferencePaper");
    assert_eq!(conn_conf["proceedingsTitle"], "Proceedings of ICML 2024");
    assert!(conn_conf.get("publicationTitle").is_none());
    let conn_creators = conn_conf["creators"].as_array().unwrap();
    assert!(
        conn_creators
            .iter()
            .any(|c| c["creatorType"] == "translator" && c["lastName"] == "Lator"),
        "expected translator in connector creators: {conn_creators:?}"
    );
    let conn_chap = bib_entry_to_connector_item_with_options(chap, &[], false);
    assert_eq!(conn_chap["itemType"], "bookSection");
    assert_eq!(conn_chap["bookTitle"], "Handbook of Climate");
    assert!(conn_chap.get("publicationTitle").is_none());

    // 5. extra issued: parsing & extract_year boundaries (<1800, 5+ digit tokens)
    let hist = &backend.get_by_keys(&["HIST0003"]).unwrap()[0];
    assert_eq!(hist.year, "1687");
    assert_eq!(hist.csl_json["issued"]["date-parts"], json!([[1687, 7, 5]]));

    let digits = &backend.get_by_keys(&["DIGITS04"]).unwrap()[0];
    assert_eq!(
        digits.year, "",
        "5-digit token must not match 4-digit year: {}",
        digits.year
    );
    let short_dt = &backend.get_by_keys(&["SHORT008"]).unwrap()[0];
    assert_eq!(short_dt.year, "");

    // 6. Unicode case-folding for library name, collection name, and citekey
    let lib = backend.resolve_library("équipe climat").unwrap();
    assert_eq!(lib.group_id, Some(888));

    let col_hits = backend
        .collection_entries_with_library("électricité", None)
        .unwrap();
    assert_eq!(col_hits.len(), 1);
    assert_eq!(col_hits[0].key, "CONF0001");

    let filtered_hits = backend
        .search_entries_in_library(
            "",
            10,
            &ZoteroSearchFilter {
                collection: Some("ÉLECTRICITÉ".to_string()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    assert_eq!(filtered_hits.len(), 1);
    assert_eq!(filtered_hits[0].key, "CONF0001");

    let by_ck = backend.get_by_keys(&["@Müller1687"]).unwrap();
    assert_eq!(by_ck[0].key, "HIST0003");
}
