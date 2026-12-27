use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use wordx_pkg::{DocxPackage, NewDocOptions, SaveOptions, create_new_docx, sha256_file_hex};

mod common;
use common::TempDirGuard;

fn save_plain(pkg: &mut DocxPackage, path: &Path) {
    pkg.save_atomic(
        path,
        SaveOptions {
            session_backup: false,
            strip_quarantine: false,
            expected_sha256: None,
        },
    )
    .unwrap();
}

fn run_wordx(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_wordx"))
        .args(args)
        .output()
        .unwrap()
}

fn run_wordx_ok(args: &[&str]) -> Output {
    let out = run_wordx(args);
    assert!(
        out.status.success(),
        "wordx {:?} failed (status={}):\nstdout={}\nstderr={}",
        args,
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn run_wordx_json(args: &[&str]) -> Value {
    let out = run_wordx_ok(args);
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "invalid JSON from wordx {:?}: {e}\nstdout={}",
            args,
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

fn write_tiny_png(path: &Path) {
    fs::write(
        path,
        [
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ],
    )
    .unwrap();
}

#[test]
fn issue_438_read_all_parts_para_range_limit_zero_and_rendering() {
    let dir = TempDirGuard::create_unique("issue_438_read");
    let doc = dir.join("read_all.docx");
    create_new_docx(&doc, &NewDocOptions::default()).unwrap();

    let mut pkg = DocxPackage::open(&doc).unwrap();
    pkg.set_part_string(
        "word/document.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" mc:Ignorable="w14" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
            r#"<w:body>"#,
            r#"<w:p w14:paraId="11110001"><w:pPr><w:rPr><w:ins w:id="10" w:author="A" w:date="2026-01-01T00:00:00Z"></w:ins></w:rPr></w:pPr><w:r><w:t>Body zero</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="11110002"><w:moveFrom w:id="11" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>MovedOld</w:t></w:r></w:moveFrom><w:r><w:t>Body one</w:t></w:r></w:p>"#,
            r#"<w:p w14:paraId="11110003"><w:fldSimple w:instr=" REF _Ref1 \h "><w:r><w:t>Fig 1</w:t></w:r></w:fldSimple></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        ),
    );
    pkg.set_part_string(
        "word/header10.xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Header ten</w:t></w:r></w:p></w:hdr>"#,
    );
    pkg.set_part_string(
        "word/header2.xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Header two</w:t></w:r></w:p></w:hdr>"#,
    );
    save_plain(&mut pkg, &doc);
    let doc_s = doc.to_str().unwrap();

    // 1. --part all with id: selector must not error on header parts lacking that paraId.
    let by_id = run_wordx_json(&[
        "read",
        doc_s,
        "--part",
        "all",
        "--para",
        "id:11110002",
        "--format",
        "json",
    ]);
    let items = by_id.as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["part"], "word/document.xml");

    // 2. --part all with --limit 0 returns 0 items (not 1).
    let lim0 = run_wordx_json(&[
        "read", doc_s, "--part", "all", "--limit", "0", "--format", "json",
    ]);
    assert_eq!(lim0["returned"], 0);
    assert_eq!(lim0["items"].as_array().unwrap().len(), 0);
    assert_eq!(lim0["total"], 5);

    // 3. --part all global --range p2..p3 selects doc p2 + header2 p0 in natural numeric order.
    let ranged = run_wordx_json(&[
        "read", doc_s, "--part", "all", "--range", "p2..p3", "--format", "json",
    ]);
    let r_items = ranged.as_array().unwrap();
    assert_eq!(r_items.len(), 2);
    assert_eq!(r_items[0]["part"], "word/document.xml");
    assert_eq!(r_items[1]["part"], "word/header2.xml");

    // 4. search --limit 0 returns 0 items.
    let slim0 = run_wordx_json(&["search", doc_s, "Body", "--limit", "0", "--json"]);
    assert_eq!(slim0["returned"], 0);
    assert_eq!(slim0["items"].as_array().unwrap().len(), 0);

    // 5. moveFrom rendered in original, hidden in final; paired pPr/rPr/ins does not emit {++} in markup.
    let orig = run_wordx_json(&["read", doc_s, "--view", "original", "--format", "json"]);
    assert!(orig[1]["text"].as_str().unwrap().contains("MovedOld"));
    let final_v = run_wordx_json(&["read", doc_s, "--view", "final", "--format", "json"]);
    assert!(!final_v[1]["text"].as_str().unwrap().contains("MovedOld"));
    let markup = run_wordx_json(&["read", doc_s, "--view", "markup", "--format", "json"]);
    assert!(!markup[0]["text"].as_str().unwrap().contains("{++}"));
    assert!(markup[2]["text"].as_str().unwrap().contains("Fig 1"));
}

#[test]
fn issue_438_validate_and_doc_cmds() {
    let dir = TempDirGuard::create_unique("issue_438_doc");
    let doc = dir.join("doc_bugs.docx");
    create_new_docx(&doc, &NewDocOptions::default()).unwrap();

    let mut pkg = DocxPackage::open(&doc).unwrap();
    pkg.set_part_bytes("word/media/", Vec::new());
    pkg.set_part_string(
        "word/footnotes.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:footnote w:id="1"><w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r></w:p></w:footnote>"#,
            r#"<w:footnote w:id="2"><w:p><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p></w:footnote>"#,
            r#"</w:footnotes>"#,
        ),
    );
    pkg.set_part_string(
        "docProps/core.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dcterms="http://purl.org/dc/terms/">"#,
            r#"<cp:revision><![CDATA[bad_int]]></cp:revision>"#,
            r#"</cp:coreProperties>"#,
        ),
    );
    save_plain(&mut pkg, &doc);
    let doc_s = doc.to_str().unwrap();

    let val_out = run_wordx(&["validate", doc_s, "--json"]);
    assert!(!val_out.status.success());
    let val_json: Value = serde_json::from_slice(&val_out.stdout).unwrap();
    assert_eq!(val_json["unused_media_count"], 0);
    let errs = val_json["part_errors"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        errs.contains("FLD-UNBALANCED"),
        "expected per-footnote FLD-UNBALANCED: {errs}"
    );
    assert!(
        errs.contains("invalid integer 'bad_int'"),
        "expected CData validation error: {errs}"
    );

    // check-dir does not double-count duplicate zip entries / docPr IDs / footnote citation errors.
    let dir_check = dir.join("checkdir");
    fs::create_dir_all(&dir_check).unwrap();
    let cd_doc = dir_check.join("one.docx");
    create_new_docx(&cd_doc, &NewDocOptions::default()).unwrap();
    let mut cpkg = DocxPackage::open(&cd_doc).unwrap();
    cpkg.set_part_string(
        "word/document.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing">"#,
            r#"<w:body><w:p><w:r><w:drawing><wp:inline><wp:docPr id="42" name="P1"/></wp:inline></w:drawing></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><wp:inline><wp:docPr id="42" name="P2"/></wp:inline></w:drawing></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        ),
    );
    save_plain(&mut cpkg, &cd_doc);
    let cd_out = run_wordx(&["check-dir", dir_check.to_str().unwrap(), "--json"]);
    assert!(!cd_out.status.success());
    let cd_json: Value = serde_json::from_slice(&cd_out.stdout).unwrap();
    assert_eq!(cd_json["files"][0]["validate_errors"], 1, "{cd_json}");

    // Empty delimiter in list add must fail cleanly; 9..=255: time string must NOT strip "09:".
    let list_doc = dir.join("list.docx");
    create_new_docx(&list_doc, &NewDocOptions::default()).unwrap();
    let list_s = list_doc.to_str().unwrap();
    let bad_delim = run_wordx(&[
        "list",
        "add",
        list_s,
        "--items",
        "09:30 Call",
        "--delimiter",
        "",
    ]);
    assert!(!bad_delim.status.success());

    run_wordx_ok(&["list", "add", list_s, "--items", "09:30 Call"]);
    let list_read = run_wordx_json(&["read", list_s, "--format", "json"]);
    let last_text = list_read.as_array().unwrap().last().unwrap()["text"]
        .as_str()
        .unwrap();
    assert_eq!(last_text, "09:30 Call");

    // merge --if-match checked against base when output does not exist yet
    let base = dir.join("base.docx");
    let part = dir.join("part.docx");
    let merged = dir.join("merged.docx");
    create_new_docx(&base, &NewDocOptions::default()).unwrap();
    create_new_docx(&part, &NewDocOptions::default()).unwrap();
    let bad_merge = run_wordx(&[
        "merge",
        base.to_str().unwrap(),
        part.to_str().unwrap(),
        "-o",
        merged.to_str().unwrap(),
        "--if-match",
        "00000000",
    ]);
    assert!(!bad_merge.status.success());
    let base_sha = sha256_file_hex(&base).unwrap();
    run_wordx_ok(&[
        "merge",
        base.to_str().unwrap(),
        part.to_str().unwrap(),
        "-o",
        merged.to_str().unwrap(),
        "--if-match",
        &base_sha,
    ]);
    assert!(merged.is_file());
}

#[test]
fn issue_438_sanitize_links_footnotes_style_import_and_export_md() {
    let dir = TempDirGuard::create_unique("issue_438_doc2");

    // 1. sanitize: people.xml anonymization, empty word/activeX/ dir, multi-part r:link sum
    let san_doc = dir.join("sanitize.docx");
    create_new_docx(&san_doc, &NewDocOptions::default()).unwrap();
    let mut spkg = DocxPackage::open(&san_doc).unwrap();
    spkg.set_part_bytes("word/activeX/", Vec::new());
    spkg.set_part_string(
        "word/people.xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w15:people xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml"><w15:person w15:author="Secret Reviewer"/></w15:people>"#,
    );
    spkg.set_part_string(
        "word/document.xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><a:blip r:link="rId99"/></w:r></w:p><w:sectPr/></w:body></w:document>"#,
    );
    spkg.set_part_string(
        "word/header1.xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:p><w:r><a:blip r:link="rId98"/></w:r></w:p></w:hdr>"#,
    );
    save_plain(&mut spkg, &san_doc);
    let san_rep = run_wordx_json(&[
        "sanitize",
        san_doc.to_str().unwrap(),
        "--anonymize-authors",
        "Reviewer A",
        "--strip-macros",
        "--strip-tracking-links",
        "--json",
    ]);
    assert_eq!(san_rep["tracking_links_stripped"], 2);
    let after_san = DocxPackage::open(&san_doc).unwrap();
    assert!(!after_san.part_names().iter().any(|p| p == "word/activeX/"));
    let people_after = after_san.read_part_string("word/people.xml").unwrap();
    assert!(!people_after.contains("Secret Reviewer"));
    assert!(people_after.contains("Reviewer A"));

    // 2. link check: rId-less hyperlink, wrong relationship type error, --part all
    let lnk_doc = dir.join("links.docx");
    create_new_docx(&lnk_doc, &NewDocOptions::default()).unwrap();
    let mut lpkg = DocxPackage::open(&lnk_doc).unwrap();
    lpkg.set_part_string(
        "word/document.xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:hyperlink><w:r><w:t>NoRid</w:t></w:r></w:hyperlink><w:hyperlink r:id="rId2"><w:r><w:t>WrongType</w:t></w:r></w:hyperlink></w:p><w:sectPr/></w:body></w:document>"#,
    );
    lpkg.set_part_string(
        "word/_rels/document.xml.rels",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/x.png"/></Relationships>"#,
    );
    lpkg.set_part_string(
        "word/header1.xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:p><w:hyperlink r:id="rIdMissing"><w:r><w:t>HdrBroken</w:t></w:r></w:hyperlink></w:p></w:hdr>"#,
    );
    save_plain(&mut lpkg, &lnk_doc);
    let chk_out = run_wordx(&[
        "link",
        "check",
        lnk_doc.to_str().unwrap(),
        "--part",
        "all",
        "--json",
    ]);
    assert!(!chk_out.status.success());
    let chk_json: Value = serde_json::from_slice(&chk_out.stdout).unwrap();
    assert_eq!(chk_json["broken_count"], 3, "{chk_json}");
    let reasons: Vec<&str> = chk_json["broken"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["reason"].as_str().unwrap())
        .collect();
    assert!(
        reasons
            .iter()
            .any(|r| r.contains("hyperlink relationship Type"))
    );
    assert!(reasons.iter().any(|r| r.contains("missing both r:id")));
    assert!(reasons.iter().any(|r| r.contains("rIdMissing")));

    // 3. footnote add + convert + style import on missing rels / self-closing Tags / single-quoted Id='rId1' / theme2
    let fn_doc = dir.join("fn.docx");
    create_new_docx(&fn_doc, &NewDocOptions::default()).unwrap();
    let mut fpkg = DocxPackage::open(&fn_doc).unwrap();
    fpkg.remove_part("word/_rels/document.xml.rels");
    fpkg.set_part_string(
        "[Content_Types].xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#,
    );
    fpkg.set_part_string(
        "word/document.xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Claim text</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#,
    );
    save_plain(&mut fpkg, &fn_doc);

    run_wordx_ok(&[
        "footnote",
        "add",
        fn_doc.to_str().unwrap(),
        "--para",
        "p0",
        "--text",
        "Note body",
    ]);
    let mut fpkg2 = DocxPackage::open(&fn_doc).unwrap();
    // Attach a hyperlink in footnotes.xml + footnotes.xml.rels and verify convert migrates it to endnotes.xml.rels
    let fn_xml = fpkg2.read_part_string("word/footnotes.xml").unwrap();
    let fn_with_link = fn_xml.replace(
        " Note body</w:t></w:r>",
        r#" Note body</w:t></w:r><w:hyperlink r:id="rId1"><w:r><w:t>Link</w:t></w:r></w:hyperlink>"#,
    );
    fpkg2.set_part_string("word/footnotes.xml", &fn_with_link);
    fpkg2.set_part_string(
        "word/_rels/footnotes.xml.rels",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id='rId1' Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org" TargetMode="External"/></Relationships>"#,
    );
    save_plain(&mut fpkg2, &fn_doc);
    run_wordx_ok(&[
        "footnote",
        "convert",
        fn_doc.to_str().unwrap(),
        "--all",
        "--to",
        "endnote",
    ]);
    let fpkg3 = DocxPackage::open(&fn_doc).unwrap();
    assert!(fpkg3.has_part("word/_rels/endnotes.xml.rels"));
    assert!(
        fpkg3
            .read_part_string("word/_rels/endnotes.xml.rels")
            .unwrap()
            .contains("https://example.org")
    );

    // style import with custom theme2.xml and self-closing rels
    let ref_doc = dir.join("ref_theme.docx");
    create_new_docx(&ref_doc, &NewDocOptions::default()).unwrap();
    let mut rpkg = DocxPackage::open(&ref_doc).unwrap();
    rpkg.set_part_string(
        "word/theme/theme2.xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Custom"/>"#,
    );
    save_plain(&mut rpkg, &ref_doc);
    let tgt_doc = dir.join("tgt_theme.docx");
    create_new_docx(&tgt_doc, &NewDocOptions::default()).unwrap();
    let mut tpkg = DocxPackage::open(&tgt_doc).unwrap();
    tpkg.set_part_string(
        "word/_rels/document.xml.rels",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"/>"#,
    );
    save_plain(&mut tpkg, &tgt_doc);
    let sty_rep = run_wordx_json(&[
        "style",
        "import",
        tgt_doc.to_str().unwrap(),
        "--from",
        ref_doc.to_str().unwrap(),
        "--include-theme",
        "--json",
    ]);
    assert_eq!(sty_rep["theme_imported"], true);
    let tpkg_after = DocxPackage::open(&tgt_doc).unwrap();
    assert!(tpkg_after.has_part("word/theme/theme2.xml"));

    // 4. export md --extract-media with sibling paths emits "../assets/media/..."
    let md_doc = dir.join("pic.docx");
    create_new_docx(&md_doc, &NewDocOptions::default()).unwrap();
    let png = dir.join("tiny.png");
    write_tiny_png(&png);
    run_wordx_ok(&[
        "figure",
        "insert",
        md_doc.to_str().unwrap(),
        "--image",
        png.to_str().unwrap(),
    ]);
    let out_md = dir.join("docs").join("out.md");
    let media_dir = dir.join("assets").join("media");
    let md_rep = run_wordx_json(&[
        "export",
        "md",
        md_doc.to_str().unwrap(),
        "-o",
        out_md.to_str().unwrap(),
        "--extract-media",
        media_dir.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(md_rep["media_files_written"], 1);
    let md_text = fs::read_to_string(&out_md).unwrap();
    assert!(
        md_text.contains("../assets/media/"),
        "got markdown:\n{md_text}"
    );
}

#[test]
fn issue_438_cite_cmds_and_lint_help() {
    let dir = TempDirGuard::create_unique("issue_438_cite");
    let bib = dir.join("refs.bib");
    fs::write(
        &bib,
        concat!(
            "@article{smith2020,\n",
            "  author = {Smith, Alice},\n",
            "  title = {Climate Dynamics},\n",
            "  journal = {Nature},\n",
            "  year = {2020}\n",
            "}\n",
            "@article{jones2021,\n",
            "  author = {Jones, Bob},\n",
            "  title = {Ocean Heat},\n",
            "  journal = {Science},\n",
            "  year = {2021}\n",
            "}\n",
        ),
    )
    .unwrap();
    let bib_s = bib.to_str().unwrap();

    // 1. cite list --bib --type journalArticle (Zotero camelCase) & --limit 0
    let cl_type = run_wordx_json(&[
        "cite",
        "list",
        "--bib",
        bib_s,
        "--type",
        "journalArticle",
        "--json",
    ]);
    assert_eq!(cl_type.as_array().unwrap().len(), 2);
    let cl_lim0 = run_wordx_json(&[
        "cite",
        "list",
        "--bib",
        bib_s,
        "--type",
        "journalArticle",
        "--limit",
        "0",
        "--json",
    ]);
    assert_eq!(cl_lim0.as_array().unwrap().len(), 0);

    // 2. lint --help shows actual profiles, not chinese-thesis
    let lint_help = run_wordx_ok(&["lint", "--help"]);
    let help_txt = String::from_utf8_lossy(&lint_help.stdout);
    assert!(!help_txt.contains("chinese-thesis"), "{help_txt}");
    assert!(help_txt.contains("submission"), "{help_txt}");

    // 3. cite inject inside <w:ins>, self-closing <w:p/>, --item-specs (@citekey / citation-key / trim / []), --bib+--db conflict, --mode endnote --display
    let doc = dir.join("cite.docx");
    create_new_docx(&doc, &NewDocOptions::default()).unwrap();
    let mut pkg = DocxPackage::open(&doc).unwrap();
    pkg.set_part_string(
        "word/document.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p><w:ins w:id="5" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>Claim text</w:t></w:r></w:ins></w:p>"#,
            r#"<w:p/>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:keepNext/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>References</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        ),
    );
    save_plain(&mut pkg, &doc);
    let doc_s = doc.to_str().unwrap();

    // --bib + --db conflict
    let conflict = run_wordx(&[
        "cite",
        "inject",
        doc_s,
        "--para",
        "p0",
        "--keys",
        "smith2020",
        "--bib",
        bib_s,
        "--db",
        bib_s,
    ]);
    assert!(!conflict.status.success());

    // empty [] item-specs rejected
    let empty_specs = run_wordx(&[
        "cite",
        "inject",
        doc_s,
        "--para",
        "p0",
        "--item-specs",
        "[]",
        "--bib",
        bib_s,
    ]);
    assert!(!empty_specs.status.success());

    // inject live inside <w:ins> after "Claim text" with citation-key & @citekey
    run_wordx_ok(&[
        "cite",
        "inject",
        doc_s,
        "--para",
        "p0",
        "--after",
        "Claim text",
        "--item-specs",
        r#"[{"citation-key":" @smith2020 ","locator":"42"}]"#,
        "--bib",
        bib_s,
    ]);
    // inject into self-closing <w:p/> (now p1) in endnote mode with --display override
    run_wordx_ok(&[
        "cite",
        "inject",
        doc_s,
        "--para",
        "p1",
        "--keys",
        "jones2021",
        "--mode",
        "endnote",
        "--display",
        "{Custom Jones, 2021}",
        "--bib",
        bib_s,
    ]);
    let after_inj = DocxPackage::open(&doc).unwrap();
    let doc_xml = after_inj.read_part_string("word/document.xml").unwrap();
    assert!(
        !doc_xml.contains("<w:ins w:id=\"5\" w:author=\"Ed\" w:date=\"2026-01-01T00:00:00Z\"/>"),
        "{doc_xml}"
    );
    assert!(doc_xml.contains(r#""locator":"42""#), "{doc_xml}");
    assert!(doc_xml.contains("{Custom Jones, 2021}"), "{doc_xml}");

    // cite bib-init after Heading1 strips Heading1/keepNext/outlineLvl
    run_wordx_ok(&["cite", "bib-init", doc_s, "--after", "p2"]);
    let after_bib = DocxPackage::open(&doc).unwrap();
    let doc_bib = after_bib.read_part_string("word/document.xml").unwrap();
    let bib_p = doc_bib.rsplit("<w:p>").next().unwrap();
    assert!(!bib_p.contains("Heading1"), "{bib_p}");
    assert!(!bib_p.contains("outlineLvl"), "{bib_p}");

    // cite edit --update-attrs + scalar --prefix keeps both; --field 1 does not steal style from field 0
    run_wordx_ok(&[
        "cite",
        "edit",
        doc_s,
        "--field",
        "0",
        "--update-attrs",
        r#"{"locator":"99"}"#,
        "--prefix",
        "see ",
    ]);
    let after_edit = DocxPackage::open(&doc).unwrap();
    let doc_edit = after_edit.read_part_string("word/document.xml").unwrap();
    assert!(doc_edit.contains(r#""locator":"99""#), "{doc_edit}");
    assert!(doc_edit.contains(r#""prefix":"see ""#), "{doc_edit}");

    // cite switch-style --dry-run --diff emits diff preview
    let sw_diff = run_wordx_ok(&[
        "--diff",
        "cite",
        "switch-style",
        doc_s,
        "--style",
        "apa7",
        "--sync-preview",
        "true",
        "--dry-run",
    ]);
    let sw_stdout = String::from_utf8_lossy(&sw_diff.stdout);
    assert!(
        sw_stdout.contains("--- a/"),
        "expected diff preview: {sw_stdout}"
    );

    // cite inject --part footnotes --note-id 2 --anchor scopes anchor matching inside note 2
    let note_doc = dir.join("note_scope.docx");
    create_new_docx(&note_doc, &NewDocOptions::default()).unwrap();
    let mut npkg = DocxPackage::open(&note_doc).unwrap();
    npkg.set_part_string(
        "word/footnotes.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:footnote w:id="1"><w:p><w:r><w:t>Shared anchor</w:t></w:r></w:p></w:footnote>"#,
            r#"<w:footnote w:id="2"><w:p><w:r><w:t>Shared anchor</w:t></w:r></w:p></w:footnote>"#,
            r#"</w:footnotes>"#,
        ),
    );
    save_plain(&mut npkg, &note_doc);
    run_wordx_ok(&[
        "cite",
        "inject",
        note_doc.to_str().unwrap(),
        "--part",
        "footnotes",
        "--note-id",
        "2",
        "--anchor",
        "Shared anchor",
        "--keys",
        "smith2020",
        "--bib",
        bib_s,
    ]);
    let fn_after_inj = DocxPackage::open(&note_doc)
        .unwrap()
        .read_part_string("word/footnotes.xml")
        .unwrap();
    let fn2_slice = fn_after_inj.split(r#"w:id="2""#).nth(1).unwrap();
    assert!(fn2_slice.contains("ADDIN ZOTERO_ITEM"), "{fn_after_inj}");

    // cite repair --harden-bib-style --dry-run --diff emits diff preview
    let rep_diff = run_wordx_ok(&[
        "--diff",
        "cite",
        "repair",
        doc_s,
        "--harden-bib-style",
        "--dry-run",
    ]);
    let rep_stdout = String::from_utf8_lossy(&rep_diff.stdout);
    assert!(
        rep_stdout.contains("--- a/"),
        "expected repair diff preview: {rep_stdout}"
    );

    // cite relink --style author-year no-op --if-match fails cleanly on wrong sha
    let rel_bad_sha = run_wordx(&[
        "cite",
        "relink",
        doc_s,
        "--bib",
        bib_s,
        "--style",
        "author-year",
        "--if-match",
        "00000000",
    ]);
    assert!(!rel_bad_sha.status.success());
}

#[test]
fn issue_438_review_figure_table_format_and_batch() {
    let dir = TempDirGuard::create_unique("issue_438_rev_fig_batch");

    // 1. review list --part body, --part all --para p0, and review stats multi-part/move/pr_change
    let rev_doc = dir.join("rev.docx");
    create_new_docx(&rev_doc, &NewDocOptions::default()).unwrap();
    let mut pkg = DocxPackage::open(&rev_doc).unwrap();
    pkg.set_part_string(
        "word/document.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pPrChange w:id="10" w:author="A" w:date="2026-01-01T00:00:00Z"><w:pPr/></w:pPrChange></w:pPr><w:ins w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>BodyIns</w:t></w:r></w:ins><w:moveFrom w:id="3" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>M</w:t></w:r></w:moveFrom></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        ),
    );
    pkg.set_part_string(
        "word/header1.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:p><w:ins w:id="2" w:author="B" w:date="2026-01-01T00:00:00Z"><w:r><w:t>HdrIns</w:t></w:r></w:ins></w:p>"#,
            r#"</w:hdr>"#,
        ),
    );
    save_plain(&mut pkg, &rev_doc);
    let rev_s = rev_doc.to_str().unwrap();

    let body_only = run_wordx_json(&["review", "list", rev_s, "--part", "body", "--json"]);
    assert_eq!(body_only.as_array().unwrap().len(), 3);
    let all_p0 = run_wordx_json(&[
        "review", "list", rev_s, "--part", "all", "--para", "p0", "--json",
    ]);
    assert_eq!(all_p0.as_array().unwrap().len(), 4);
    let stats_json = run_wordx_json(&["review", "stats", rev_s, "--json"]);
    assert_eq!(stats_json["ins_count"], 2);
    assert_eq!(stats_json["moves_from"], 1);
    assert_eq!(stats_json["prop_changes"], 1);

    // 2. review export-clean --dry-run --diff works even with non-existent nested output parent dir
    let clean_out = dir.join("nested").join("clean.docx");
    let exp_out = run_wordx_ok(&[
        "--diff",
        "review",
        "export-clean",
        rev_s,
        "-o",
        clean_out.to_str().unwrap(),
        "--dry-run",
    ]);
    let exp_stdout = String::from_utf8_lossy(&exp_out.stdout);
    assert!(
        exp_stdout.contains("--- a/"),
        "expected diff preview: {exp_stdout}"
    );
    assert!(!clean_out.exists());

    // 3. batch AcceptAll accepts across header1.xml, TableDeleteRow respects track, ListAdd preserves '|'
    let batch_doc = dir.join("batch.docx");
    fs::copy(&rev_doc, &batch_doc).unwrap();
    let batch_file = dir.join("ops.json");
    fs::write(
        &batch_file,
        r#"{"ops":[
            {"op":"accept_all","strip_comments":false},
            {"op":"list_add","kind":"bullet","items":["Left | Right"]}
        ]}"#,
    )
    .unwrap();
    run_wordx_ok(&[
        "batch",
        "--script",
        batch_file.to_str().unwrap(),
        batch_doc.to_str().unwrap(),
    ]);
    let after_batch = DocxPackage::open(&batch_doc).unwrap();
    let hdr_after = after_batch.read_part_string("word/header1.xml").unwrap();
    assert!(
        !hdr_after.contains("<w:ins"),
        "header1.xml not accepted: {hdr_after}"
    );
    let doc_after = after_batch.read_part_string("word/document.xml").unwrap();
    assert!(
        doc_after.contains("Left | Right"),
        "ListAdd split pipe: {doc_after}"
    );

    // batch TableDeleteRow honors per-op track: true
    let tbl_batch_doc = dir.join("tbl_batch.docx");
    create_new_docx(&tbl_batch_doc, &NewDocOptions::default()).unwrap();
    let mut tb_pkg = DocxPackage::open(&tbl_batch_doc).unwrap();
    tb_pkg.set_part_string(
        "word/document.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>R0</w:t></w:r></w:p></w:tc></w:tr><w:tr><w:tc><w:p><w:r><w:t>R1</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        ),
    );
    save_plain(&mut tb_pkg, &tbl_batch_doc);
    let tb_script = dir.join("tbl_ops.json");
    fs::write(
        &tb_script,
        r#"{"ops":[{"op":"table_delete_row","table":0,"row":1,"track":true}]}"#,
    )
    .unwrap();
    run_wordx_ok(&[
        "batch",
        "--script",
        tb_script.to_str().unwrap(),
        tbl_batch_doc.to_str().unwrap(),
    ]);
    let tb_after = DocxPackage::open(&tbl_batch_doc)
        .unwrap()
        .read_part_string("word/document.xml")
        .unwrap();
    assert!(
        tb_after.contains("<w:del"),
        "tracked row delete missing <w:del>: {tb_after}"
    );

    // 4. figure replace clears <a:srcRect/> even on same-extension single-use replace,
    //    avoids shared-rId overwrite when <w:del> uses same rId, and figure insert avoids footnote docPr IDs
    let fig_doc = dir.join("fig.docx");
    create_new_docx(&fig_doc, &NewDocOptions::default()).unwrap();
    let png1 = dir.join("a.png");
    let png2 = dir.join("b.png");
    write_tiny_png(&png1);
    write_tiny_png(&png2);
    run_wordx_ok(&[
        "figure",
        "insert",
        fig_doc.to_str().unwrap(),
        "--image",
        png1.to_str().unwrap(),
    ]);
    let mut fpkg = DocxPackage::open(&fig_doc).unwrap();
    let fdoc = fpkg.read_part_string("word/document.xml").unwrap();
    let fdoc_cropped = fdoc.replace("<pic:blipFill>", "<pic:blipFill><a:srcRect l=\"10000\"/>");
    fpkg.set_part_string("word/document.xml", &fdoc_cropped);
    save_plain(&mut fpkg, &fig_doc);
    run_wordx_ok(&[
        "figure",
        "replace",
        fig_doc.to_str().unwrap(),
        "--figure",
        "0",
        "--image",
        png2.to_str().unwrap(),
    ]);
    let mut fpkg_after = DocxPackage::open(&fig_doc).unwrap();
    let fdoc_after = fpkg_after.read_part_string("word/document.xml").unwrap();
    assert!(
        !fdoc_after.contains("srcRect"),
        "stale srcRect survived: {fdoc_after}"
    );
    // Add footnote with docPr id=100; next figure insert must not reuse id=100
    fpkg_after.set_part_string(
        "word/footnotes.xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"><w:footnote w:id="1"><w:p><w:r><w:drawing><wp:inline><wp:docPr id="2" name="FnPic"/></wp:inline></w:drawing></w:r></w:p></w:footnote></w:footnotes>"#,
    );
    save_plain(&mut fpkg_after, &fig_doc);
    let ins2 = run_wordx_json(&[
        "figure",
        "insert",
        fig_doc.to_str().unwrap(),
        "--image",
        png1.to_str().unwrap(),
        "--json",
    ]);
    assert!(ins2["media_path"].as_str().is_some());
    let doc_after_ins2 = DocxPackage::open(&fig_doc)
        .unwrap()
        .read_part_string("word/document.xml")
        .unwrap();
    assert!(
        !doc_after_ins2.contains(r#"<wp:docPr id="2""#),
        "collided with footnote docPr id=2: {doc_after_ins2}"
    );

    // Shared rId inside <w:del> must prevent in-place overwrite on figure replace
    let shared_doc = dir.join("shared_fig.docx");
    create_new_docx(&shared_doc, &NewDocOptions::default()).unwrap();
    run_wordx_ok(&[
        "figure",
        "insert",
        shared_doc.to_str().unwrap(),
        "--image",
        png1.to_str().unwrap(),
    ]);
    let mut spkg = DocxPackage::open(&shared_doc).unwrap();
    let sdoc = spkg.read_part_string("word/document.xml").unwrap();
    let d_start = sdoc.find("<w:drawing").unwrap();
    let d_end = sdoc.find("</w:drawing>").unwrap() + "</w:drawing>".len();
    let drawing_xml = &sdoc[d_start..d_end];
    let del_copy = format!(
        r#"<w:p><w:del w:id="99" w:author="X" w:date="2026-01-01T00:00:00Z"><w:r>{drawing_xml}</w:r></w:del></w:p>"#
    );
    let insert_at = sdoc.find("<w:sectPr").unwrap();
    let mut new_sdoc = sdoc.clone();
    new_sdoc.insert_str(insert_at, &del_copy);
    spkg.set_part_string("word/document.xml", &new_sdoc);
    save_plain(&mut spkg, &shared_doc);
    let rep_shared = run_wordx_json(&[
        "figure",
        "replace",
        shared_doc.to_str().unwrap(),
        "--figure",
        "0",
        "--image",
        png2.to_str().unwrap(),
        "--json",
    ]);
    assert_ne!(rep_shared["media_path"], "word/media/image1.png");

    // 5. format --dry-run --diff on compat, toc-styles, and replace-font emits diff preview
    let fmt_diff = run_wordx_ok(&[
        "--diff",
        "format",
        "compat",
        fig_doc.to_str().unwrap(),
        "--upgrade",
        "16",
        "--dry-run",
    ]);
    let fmt_stdout = String::from_utf8_lossy(&fmt_diff.stdout);
    assert!(
        fmt_stdout.contains("--- a/"),
        "expected compat diff: {fmt_stdout}"
    );
    let toc_diff = run_wordx_ok(&[
        "--diff",
        "format",
        "toc-styles",
        fig_doc.to_str().unwrap(),
        "--dry-run",
    ]);
    assert!(String::from_utf8_lossy(&toc_diff.stdout).contains("--- a/"));

    // 6. table append-row / insert-row reject empty --delimiter ""
    let tbl_doc = dir.join("tbl.docx");
    create_new_docx(&tbl_doc, &NewDocOptions::default()).unwrap();
    let bad_row = run_wordx(&[
        "table",
        "append-row",
        tbl_doc.to_str().unwrap(),
        "--cells",
        "a|b",
        "--delimiter",
        "",
    ]);
    assert!(!bad_row.status.success());

    // 7. terminal escaping strips ESC control sequences in human CLI read output
    let esc_doc = dir.join("esc.docx");
    create_new_docx(&esc_doc, &NewDocOptions::default()).unwrap();
    let mut epkg = DocxPackage::open(&esc_doc).unwrap();
    epkg.set_part_string(
        "word/document.xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Safe &#x9B;31mRed &#x202E;Bidi</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#,
    );
    save_plain(&mut epkg, &esc_doc);
    let esc_out = run_wordx_ok(&["read", esc_doc.to_str().unwrap()]);
    let esc_stdout = String::from_utf8_lossy(&esc_out.stdout);
    assert!(
        !esc_stdout.contains('\u{009b}') && !esc_stdout.contains('\u{202e}'),
        "raw control/bidi leaked: {esc_stdout:?}"
    );
}

#[test]
fn issue_438_additional_edge_cases_and_noops() {
    let dir = TempDirGuard::create_unique("issue_438_extra");

    // 1. export md --extract-media with bare output filename and stdout (no -o)
    let md_doc = dir.join("pic_bare.docx");
    create_new_docx(&md_doc, &NewDocOptions::default()).unwrap();
    let png = dir.join("tiny.png");
    write_tiny_png(&png);
    run_wordx_ok(&[
        "figure",
        "insert",
        md_doc.to_str().unwrap(),
        "--image",
        png.to_str().unwrap(),
    ]);
    let work_dir = dir.join("bare_work");
    fs::create_dir_all(&work_dir).unwrap();
    let bare_out = Command::new(env!("CARGO_BIN_EXE_wordx"))
        .current_dir(&work_dir)
        .args([
            "export",
            "md",
            md_doc.to_str().unwrap(),
            "-o",
            "out.md",
            "--extract-media",
            "media",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        bare_out.status.success(),
        "{}",
        String::from_utf8_lossy(&bare_out.stderr)
    );
    let bare_md = fs::read_to_string(work_dir.join("out.md")).unwrap();
    assert!(bare_md.contains("(media/"), "bare out.md:\n{bare_md}");

    let stdout_dir = dir.join("stdout_media");
    let stdout_out = run_wordx_ok(&[
        "export",
        "md",
        md_doc.to_str().unwrap(),
        "--extract-media",
        stdout_dir.to_str().unwrap(),
    ]);
    let stdout_md = String::from_utf8_lossy(&stdout_out.stdout);
    assert!(
        stdout_md.contains(&stdout_dir.to_string_lossy().replace('\\', "/")),
        "stdout md missing extract dir prefix:\n{stdout_md}"
    );

    // 2. style import no-op does NOT rewrite target file or create session backup
    let sty_src = dir.join("sty_src.docx");
    let sty_tgt = dir.join("sty_tgt.docx");
    create_new_docx(&sty_src, &NewDocOptions::default()).unwrap();
    create_new_docx(&sty_tgt, &NewDocOptions::default()).unwrap();
    // First import (or already identical default styles): make sure tgt already has everything
    run_wordx_ok(&[
        "style",
        "import",
        sty_tgt.to_str().unwrap(),
        "--from",
        sty_src.to_str().unwrap(),
        "--include-theme",
    ]);
    let sha_before = sha256_file_hex(&sty_tgt).unwrap();
    let noop_rep = run_wordx_json(&[
        "style",
        "import",
        sty_tgt.to_str().unwrap(),
        "--from",
        sty_src.to_str().unwrap(),
        "--include-theme",
        "--overwrite",
        "--json",
    ]);
    assert_eq!(noop_rep["dry_run"], false);
    assert_eq!(sha256_file_hex(&sty_tgt).unwrap(), sha_before);
    assert!(!dir.join("sty_tgt.backup_session.docx").exists());

    // 3. non-dry-run cite repair --harden-bib-style saves paragraph hardening fixes even when 0 citation repairs and 0 style changes
    let rep_doc = dir.join("repair_bib.docx");
    create_new_docx(&rep_doc, &NewDocOptions::default()).unwrap();
    run_wordx_ok(&["format", "bib-style", rep_doc.to_str().unwrap()]);
    let mut rpkg = DocxPackage::open(&rep_doc).unwrap();
    rpkg.set_part_string(
        "word/document.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>References</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:ind w:firstLine="420"/></w:pPr><w:r><w:t>[1] Smith A. Study. Nature, 2024.</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        ),
    );
    save_plain(&mut rpkg, &rep_doc);
    let rep_json = run_wordx_json(&[
        "cite",
        "repair",
        rep_doc.to_str().unwrap(),
        "--harden-bib-style",
        "--json",
    ]);
    assert_eq!(rep_json["report"]["repairs_applied"], 0);
    assert_eq!(rep_json["bib_style"]["styles_updated"], 0);
    assert!(rep_json["destination"].as_str().is_some());
    let rep_doc_xml = DocxPackage::open(&rep_doc)
        .unwrap()
        .read_part_string("word/document.xml")
        .unwrap();
    assert!(!rep_doc_xml.contains("firstLine"), "{rep_doc_xml}");

    // 4. format text --replace-font and format clean-outline emit --dry-run --diff
    let fmt_doc = dir.join("fmt_diff.docx");
    create_new_docx(&fmt_doc, &NewDocOptions::default()).unwrap();
    let mut fpkg = DocxPackage::open(&fmt_doc).unwrap();
    fpkg.set_part_string(
        "word/document.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:outlineLvl w:val="1"/></w:pPr><w:r><w:rPr><w:rFonts w:ascii="OldFont"/></w:rPr><w:t>Stray</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        ),
    );
    save_plain(&mut fpkg, &fmt_doc);
    let rf_diff = run_wordx_ok(&[
        "--diff",
        "format",
        "text",
        fmt_doc.to_str().unwrap(),
        "--replace-font",
        "OldFont=SimSun",
        "--dry-run",
    ]);
    assert!(String::from_utf8_lossy(&rf_diff.stdout).contains("--- a/"));
    let co_diff = run_wordx_ok(&[
        "--diff",
        "format",
        "clean-outline",
        fmt_doc.to_str().unwrap(),
        "--dry-run",
    ]);
    assert!(String::from_utf8_lossy(&co_diff.stdout).contains("--- a/"));

    // 5. figure replace does not overwrite media shared with header1.xml.rels
    let hdr_fig_doc = dir.join("hdr_shared.docx");
    create_new_docx(&hdr_fig_doc, &NewDocOptions::default()).unwrap();
    let png2 = dir.join("tiny2.png");
    write_tiny_png(&png2);
    run_wordx_ok(&[
        "figure",
        "insert",
        hdr_fig_doc.to_str().unwrap(),
        "--image",
        png.to_str().unwrap(),
    ]);
    let mut hpkg = DocxPackage::open(&hdr_fig_doc).unwrap();
    hpkg.set_part_string(
        "word/header1.xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>H</w:t></w:r></w:p></w:hdr>"#,
    );
    hpkg.set_part_string(
        "word/_rels/header1.xml.rels",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.png"/></Relationships>"#,
    );
    save_plain(&mut hpkg, &hdr_fig_doc);
    let rep_hdr = run_wordx_json(&[
        "figure",
        "replace",
        hdr_fig_doc.to_str().unwrap(),
        "--figure",
        "0",
        "--image",
        png2.to_str().unwrap(),
        "--json",
    ]);
    assert_ne!(rep_hdr["media_path"], "word/media/image1.png");

    // 6. terminal escaping in header list and format inspect
    let esc_hf = dir.join("esc_hf.docx");
    create_new_docx(&esc_hf, &NewDocOptions::default()).unwrap();
    let mut ehpkg = DocxPackage::open(&esc_hf).unwrap();
    ehpkg.set_part_string(
        "word/document.xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:rPr><w:rFonts w:ascii="Bad&#x9B;Font"/></w:rPr><w:t>Body</w:t></w:r></w:p><w:sectPr><w:headerReference w:type="default" r:id="rId1"/></w:sectPr></w:body></w:document>"#,
    );
    ehpkg.set_part_string(
        "word/_rels/document.xml.rels",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/></Relationships>"#,
    );
    ehpkg.set_part_string(
        "word/header1.xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Hdr &#x9B;31mRed &#x202E;Bidi</w:t></w:r></w:p></w:hdr>"#,
    );
    save_plain(&mut ehpkg, &esc_hf);
    let insp_out = run_wordx_ok(&["format", "inspect", esc_hf.to_str().unwrap()]);
    let insp_s = String::from_utf8_lossy(&insp_out.stdout);
    assert!(
        !insp_s.contains('\u{009b}'),
        "leaked C1 in format inspect: {insp_s:?}"
    );
    let hdr_out = run_wordx_ok(&["header", "list", esc_hf.to_str().unwrap()]);
    let hdr_s = String::from_utf8_lossy(&hdr_out.stdout);
    assert!(
        !hdr_s.contains('\u{009b}') && !hdr_s.contains('\u{202e}'),
        "leaked control/bidi in header list: {hdr_s:?}"
    );
}
