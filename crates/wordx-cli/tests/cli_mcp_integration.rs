use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use wordx_pkg::{DocxPackage, SaveOptions, sha256_file_hex};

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

fn run_wordx_json(args: &[&str]) -> Value {
    let out = run_wordx(args);
    assert!(
        out.status.success(),
        "wordx {:?} failed (status={}): stdout={} stderr={}",
        args,
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "invalid JSON from wordx {:?}: {e}\nstdout={}",
            args,
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

fn run_mcp(dir: &Path, requests: &[Value]) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_wordx"))
        .args(["mcp", "--allow-dir"])
        .arg(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        for req in requests {
            writeln!(stdin, "{}", serde_json::to_string(req).unwrap()).unwrap();
        }
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "wordx mcp failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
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

fn build_scoped_fixture(path: &Path) {
    let empty_zip: Vec<u8> =
        b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
            .to_vec();
    let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
    pkg.set_part_string(
        "[Content_Types].xml",
        r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/><Override PartName="/word/settings.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml"/><Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/></Types>"#,
    );
    pkg.set_part_string(
        "_rels/.rels",
        r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/></Relationships>"#,
    );
    pkg.set_part_string(
        "word/_rels/document.xml.rels",
        r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/></Relationships>"#,
    );
    pkg.set_part_string(
        "word/styles.xml",
        r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style><w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style><w:style w:type="paragraph" w:styleId="Caption"><w:name w:val="Caption"/></w:style></w:styles>"#,
    );
    pkg.set_part_string(
        "word/settings.xml",
        r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word/2013/wordml" w:val="12"/></w:compat></w:settings>"#,
    );
    pkg.set_part_string(
        "docProps/core.xml",
        r#"<?xml version="1.0" encoding="UTF-8"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:creator>Sample Author</dc:creator></cp:coreProperties>"#,
    );
    pkg.set_part_string(
        "word/document.xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p w:rsidR="00112233"><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Methods</w:t></w:r></w:p><w:p w:rsidR="00112233"><w:pPr><w:tabs><w:tab w:val="left" w:pos="720"/></w:tabs></w:pPr><w:r><w:t>First sentence. Second sentence -- detail.</w:t></w:r><m:oMath><m:r><m:rPr><m:sty m:val="i"/></m:rPr><m:t>x-1</m:t></m:r></m:oMath></w:p><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Results</w:t></w:r></w:p><w:p><w:pPr><w:tabs><w:tab w:val="left" w:pos="720"/></w:tabs></w:pPr><w:r><w:t>Outside section text.</w:t></w:r><m:oMath><m:r><m:rPr><m:sty m:val="i"/></m:rPr><m:t>y-2</m:t></m:r></m:oMath></w:p><w:sectPr/></w:body></w:document>"#,
    );
    save_plain(&mut pkg, path);
}

fn build_cite_math_fixture(path: &Path) {
    let empty_zip: Vec<u8> =
        b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
            .to_vec();
    let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
    pkg.set_part_string(
        "[Content_Types].xml",
        r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/></Types>"#,
    );
    pkg.set_part_string(
        "_rels/.rels",
        r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
    );
    pkg.set_part_string(
        "word/_rels/document.xml.rels",
        r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#,
    );
    pkg.set_part_string(
        "word/styles.xml",
        r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style><w:style w:type="paragraph" w:styleId="Caption"><w:name w:val="Caption"/></w:style></w:styles>"#,
    );
    let cite_json = r#"ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"cid100","citationItems":[{"id":1,"uris":["http://zotero.org/users/1/items/KEYA1000"],"itemData":{"id":1,"type":"article-journal","title":"Ref A","author":[{"family":"Doe"}],"issued":{"date-parts":[[2024]]}}}],"schema":"https://github.com/citation-style-language/schema/raw/master/csl-citation.json"}"#;
    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:t>Part one. Part two.</w:t></w:r></w:p><w:p><w:r><w:t>Cited text </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> {cite_json} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>[1]</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t>.</w:t></w:r></w:p><w:p><w:r><w:t>Formula: </w:t></w:r><m:oMath><m:r><m:t>a+b</m:t></m:r></m:oMath></w:p><w:sectPr/></w:body></w:document>"#
    );
    pkg.set_part_string("word/document.xml", &doc_xml);
    save_plain(&mut pkg, path);
}

#[test]
fn cli_sanitize_keep_metadata_and_format_compat_e2e() {
    let dir = TempDirGuard::create_unique("cli_sanitize_compat");
    let created = dir.join("created.docx");
    let created_s = created.display().to_string();

    let new_rep = run_wordx_json(&["new", &created_s, "--preset", "blank", "--json"]);
    assert!(new_rep["sha256_before"].is_null());
    assert_eq!(
        new_rep["sha256_after"].as_str().unwrap(),
        sha256_file_hex(&created).unwrap()
    );

    let doc = dir.join("doc.docx");
    let doc_s = doc.display().to_string();
    build_scoped_fixture(&doc);

    let compat_ro = run_wordx_json(&["format", "compat", &doc_s, "--json"]);
    assert_eq!(compat_ro["mode_before"], 12);
    assert_eq!(compat_ro["mode_after"], 12);

    let sha_before = sha256_file_hex(&doc).unwrap();
    let compat_up = run_wordx_json(&["format", "compat", &doc_s, "--upgrade", "15", "--json"]);
    assert_eq!(compat_up["mode_before"], 12);
    assert_eq!(compat_up["mode_after"], 15);
    assert_eq!(compat_up["sha256_before"], sha_before);
    assert_eq!(
        compat_up["sha256_after"].as_str().unwrap(),
        sha256_file_hex(&doc).unwrap()
    );

    let san_keep = run_wordx_json(&[
        "sanitize",
        &doc_s,
        "--strip-rsids",
        "--keep-metadata",
        "--json",
    ]);
    assert!(san_keep["rsids_removed"].as_u64().unwrap() > 0);
    assert_eq!(san_keep["core_fields_cleared"].as_array().unwrap().len(), 0);
    assert!(san_keep["sha256_after"].as_str().is_some());

    let pkg_kept = DocxPackage::open(&doc).unwrap();
    assert!(
        pkg_kept
            .read_part_string("docProps/core.xml")
            .unwrap()
            .contains("Sample Author")
    );

    let san_strip = run_wordx_json(&["sanitize", &doc_s, "--strip-metadata", "--json"]);
    assert!(san_strip["sha256_after"].as_str().is_some());
    let pkg_stripped = DocxPackage::open(&doc).unwrap();
    assert!(
        !pkg_stripped
            .read_part_string("docProps/core.xml")
            .unwrap()
            .contains("Sample Author")
    );
}

#[test]
fn cli_lint_json_scopes_and_dry_run_if_match_e2e() {
    let dir = TempDirGuard::create_unique("cli_scopes_lint");
    let doc = dir.join("scoped.docx");
    let doc_s = doc.display().to_string();
    build_scoped_fixture(&doc);

    let lint_obj = run_wordx_json(&[
        "lint",
        &doc_s,
        "--profile",
        "academic",
        "--section",
        "Methods",
        "--json",
    ]);
    assert_eq!(lint_obj["profile"], "academic");
    assert!(lint_obj["findings"].is_array());
    assert!(lint_obj["summary"]["total"].is_u64());
    for item in lint_obj["findings"].as_array().unwrap() {
        let idx = item["para_idx"].as_u64().unwrap();
        assert!(idx <= 1, "Methods scope leaked para_idx={idx}: {item}");
    }

    let read_obj = run_wordx_json(&["read", &doc_s, "--section", "Methods", "--format", "json"]);
    assert_eq!(read_obj.as_array().unwrap().len(), 2);

    let search_obj = run_wordx_json(&[
        "search",
        &doc_s,
        "sentence",
        "--section",
        "Methods",
        "--json",
    ]);
    assert_eq!(search_obj.as_array().unwrap().len(), 1);

    let clear_tabs = run_wordx_json(&[
        "format",
        "para",
        &doc_s,
        "--section",
        "Methods",
        "--clear-tabs",
        "--json",
    ]);
    assert_eq!(clear_tabs["items_updated"], 1);
    assert!(clear_tabs["sha256_after"].as_str().is_some());

    let fmt_math = run_wordx_json(&[
        "format",
        "math",
        &doc_s,
        "--para",
        "p1",
        "--fix-minus",
        "--json",
    ]);
    assert_eq!(fmt_math["report"]["patched_paras"], json!([1]));
    assert!(fmt_math["sha256_after"].as_str().is_some());

    let pkg_after_scopes = DocxPackage::open(&doc).unwrap();
    let doc_xml = pkg_after_scopes
        .read_part_string("word/document.xml")
        .unwrap();
    assert!(doc_xml.contains("x\u{2212}1"));
    assert!(doc_xml.contains("y-2"));
    assert!(doc_xml.contains("<w:tabs>"));

    let cur_sha = sha256_file_hex(&doc).unwrap();
    let dry_rep = run_wordx_json(&[
        "edit",
        "replace-text",
        &doc_s,
        "--para",
        "p1",
        "--old",
        "First",
        "--new",
        "Updated",
        "--dry-run",
        "--if-match",
        &cur_sha,
        "--json",
    ]);
    assert_eq!(dry_rep["sha256_before"], cur_sha);
    assert!(dry_rep["sha256_after"].is_null());
    assert_eq!(sha256_file_hex(&doc).unwrap(), cur_sha);

    let bad_match = run_wordx(&[
        "edit",
        "replace-text",
        &doc_s,
        "--para",
        "p1",
        "--old",
        "First",
        "--new",
        "Updated",
        "--if-match",
        "00000000",
        "--json",
    ]);
    assert!(!bad_match.status.success());
    assert_eq!(sha256_file_hex(&doc).unwrap(), cur_sha);
}

#[test]
fn cli_cite_remove_split_para_math_crud_and_figure_insert_e2e() {
    let dir = TempDirGuard::create_unique("cli_edit_math_fig");
    let doc = dir.join("work.docx");
    let png = dir.join("plot.png");
    let doc_s = doc.display().to_string();
    let png_s = png.display().to_string();
    build_cite_math_fixture(&doc);
    write_tiny_png(&png);

    let render_disp = run_wordx(&["math", "render", "$$a/b$$"]);
    assert!(render_disp.status.success());
    let disp_xml = String::from_utf8(render_disp.stdout).unwrap();
    assert!(disp_xml.contains("<m:oMathPara>"));
    assert!(!disp_xml.contains('$'));

    let split_rep = run_wordx_json(&[
        "edit",
        "split-para",
        &doc_s,
        "--para",
        "p0",
        "--after",
        "Part one.",
        "--json",
    ]);
    assert!(split_rep["sha256_after"].as_str().is_some());

    let math_list = run_wordx_json(&["math", "list", &doc_s, "--json"]);
    assert_eq!(math_list.as_array().unwrap().len(), 1);

    let math_rep = run_wordx_json(&[
        "math", "replace", &doc_s, "--index", "0", "--latex", "$c+d$", "--json",
    ]);
    assert!(math_rep["sha256_after"].as_str().is_some());

    let math_del = run_wordx_json(&["math", "delete", &doc_s, "--index", "0", "--json"]);
    assert!(math_del["sha256_after"].as_str().is_some());

    let cite_rem = run_wordx_json(&["cite", "remove", &doc_s, "--field", "0", "--json"]);
    assert!(cite_rem["sha256_after"].as_str().is_some());

    let fig1 = run_wordx_json(&[
        "figure",
        "insert",
        &doc_s,
        "--image",
        &png_s,
        "--para",
        "p0",
        "--caption",
        "Figure 1: Plot",
        "--caption-style",
        "Caption",
        "--caption-font",
        "Arial",
        "--caption-font-ea",
        "SimSun",
        "--caption-size",
        "10pt",
        "--caption-bold",
        "--caption-align",
        "left",
        "--align",
        "center",
        "--name",
        "PanelA",
        "--json",
    ]);
    assert!(fig1["sha256_after"].as_str().is_some());

    let fig2 = run_wordx_json(&[
        "figure", "insert", &doc_s, "--image", &png_s, "--para", "p0", "--name", "PanelA", "--json",
    ]);
    assert!(fig2["sha256_after"].as_str().is_some());

    let final_pkg = DocxPackage::open(&doc).unwrap();
    let xml = final_pkg.read_part_string("word/document.xml").unwrap();
    assert!(!xml.contains("ZOTERO_ITEM"));
    assert!(!xml.contains("<m:oMath"));
    assert!(xml.contains("PanelA"));
    assert!(xml.contains("PanelA_2"));
    assert!(xml.contains("Arial"));
}

#[test]
fn mcp_e2e_50_tools_hashes_scopes_and_section_duality() {
    let dir = TempDirGuard::create_unique("mcp_e2e");
    let created = dir.join("mcp_new.docx");
    let doc = dir.join("mcp_doc.docx");
    let png = dir.join("mcp_img.png");
    let created_s = created.display().to_string();
    let doc_s = doc.display().to_string();
    let png_s = png.display().to_string();
    build_scoped_fixture(&doc);
    write_tiny_png(&png);

    let reqs = vec![
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}),
        json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"wordx_new","arguments":{"file":&created_s,"preset":"blank"}}
        }),
        json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"wordx_format_apply","arguments":{"file":&doc_s,"target":"compat","upgrade":15,"dry_run":true}}
        }),
        json!({
            "jsonrpc":"2.0","id":4,"method":"tools/call",
            "params":{"name":"wordx_format_apply","arguments":{"file":&doc_s,"target":"compat","upgrade":15}}
        }),
        json!({
            "jsonrpc":"2.0","id":5,"method":"tools/call",
            "params":{"name":"wordx_format_apply","arguments":{"file":&doc_s,"target":"para","section":"Methods","clear_tabs":true}}
        }),
        json!({
            "jsonrpc":"2.0","id":6,"method":"tools/call",
            "params":{"name":"wordx_format_apply","arguments":{"file":&doc_s,"target":"math","para":["p1"],"fix_minus":true}}
        }),
        json!({
            "jsonrpc":"2.0","id":7,"method":"tools/call",
            "params":{"name":"wordx_format_apply","arguments":{"file":&doc_s,"target":"page","section":0,"paper":"a4"}}
        }),
        json!({
            "jsonrpc":"2.0","id":8,"method":"tools/call",
            "params":{"name":"wordx_format_apply","arguments":{"file":&doc_s,"target":"page","section":"Methods","paper":"a4"}}
        }),
        json!({
            "jsonrpc":"2.0","id":9,"method":"tools/call",
            "params":{"name":"wordx_sanitize","arguments":{"file":&doc_s,"strip_rsids":true,"strip_metadata":false}}
        }),
        json!({
            "jsonrpc":"2.0","id":10,"method":"tools/call",
            "params":{"name":"wordx_lint","arguments":{"file":&doc_s,"profile":"academic","section":"Methods"}}
        }),
        json!({
            "jsonrpc":"2.0","id":11,"method":"tools/call",
            "params":{"name":"wordx_math_render","arguments":{"latex":"$$a/b$$"}}
        }),
        json!({
            "jsonrpc":"2.0","id":12,"method":"tools/call",
            "params":{"name":"wordx_math_render","arguments":{"file":&doc_s,"action":"list"}}
        }),
        json!({
            "jsonrpc":"2.0","id":13,"method":"tools/call",
            "params":{"name":"wordx_math_render","arguments":{"file":&doc_s,"action":"replace","index":0,"new_latex":"$u+v$"}}
        }),
        json!({
            "jsonrpc":"2.0","id":14,"method":"tools/call",
            "params":{"name":"wordx_math_render","arguments":{"file":&doc_s,"action":"delete","index":0}}
        }),
        json!({
            "jsonrpc":"2.0","id":15,"method":"tools/call",
            "params":{"name":"wordx_edit_insert_paragraph","arguments":{"file":&doc_s,"action":"split_para","para":"p1","after":"First sentence."}}
        }),
        json!({
            "jsonrpc":"2.0","id":16,"method":"tools/call",
            "params":{"name":"wordx_figure_edit","arguments":{"file":&doc_s,"action":"insert","image":&png_s,"para":"p0","caption":"Figure 1","caption_font":"Arial","name":"FigAlpha"}}
        }),
    ];

    let resps = run_mcp(&dir, &reqs);
    assert_eq!(resps.len(), 16);

    let tools = resps[0]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 50, "MCP tool count must remain exactly 50");
    let fmt_tool = tools
        .iter()
        .find(|t| t["name"] == "wordx_format_apply")
        .unwrap();
    assert_eq!(
        fmt_tool["inputSchema"]["properties"]["section"]["type"],
        json!(["string", "integer"])
    );

    let payload = |idx: usize| -> Value {
        assert_eq!(
            resps[idx]["result"]["isError"], false,
            "resp[{idx}]: {}",
            resps[idx]
        );
        serde_json::from_str(resps[idx]["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };

    let p_new = payload(1);
    assert!(p_new["sha256_before"].is_null());
    assert!(p_new["sha256_after"].as_str().is_some());

    let p_dry = payload(2);
    assert!(p_dry["sha256_before"].as_str().is_some());
    assert!(p_dry["sha256_after"].is_null());

    let p_compat = payload(3);
    assert_eq!(p_compat["mode_after"], 15);
    assert!(p_compat["sha256_after"].as_str().is_some());

    assert_eq!(payload(4)["report"]["items_updated"], 1);
    assert_eq!(payload(5)["patched_paras"], json!([1]));
    assert!(payload(6)["sha256_after"].as_str().is_some());
    assert_eq!(
        resps[7]["result"]["isError"], true,
        "string section on page target must error"
    );

    let p_san = payload(8);
    assert_eq!(
        p_san["report"]["core_fields_cleared"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert!(p_san["sha256_after"].as_str().is_some());

    let p_lint = payload(9);
    assert_eq!(p_lint["profile"], "academic");
    assert!(p_lint["items"].is_array());
    assert!(p_lint["summary"]["total"].is_u64());

    let omml = resps[10]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(omml.contains("<m:oMathPara>"));

    let p_list = payload(11);
    assert_eq!(p_list["total"], 2);
    assert_eq!(p_list["items"].as_array().unwrap().len(), 2);
    assert!(payload(12)["sha256_after"].as_str().is_some());
    assert!(payload(13)["sha256_after"].as_str().is_some());
    assert!(payload(14)["sha256_after"].as_str().is_some());
    assert!(payload(15)["sha256_after"].as_str().is_some());
}

#[test]
fn cli_global_no_backup_suppresses_session_backup_across_write_commands() {
    let dir = TempDirGuard::create_unique("cli_global_no_backup");
    let doc = dir.join("paper.docx");
    build_scoped_fixture(&doc);
    let doc_s = doc.to_string_lossy().to_string();
    let backup = wordx_pkg::session_backup_path(&doc);

    let run_isolated = |args: &[&str]| -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_wordx"))
            .env("HOME", dir.as_ref())
            .env("APPDATA", dir.as_ref())
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "wordx {:?} failed (status={}): stdout={} stderr={}",
            args,
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid JSON from wordx {:?}: {e}\nstdout={}",
                args,
                String::from_utf8_lossy(&out.stdout)
            )
        })
    };

    // Baseline without --no-backup creates *.backup_session.docx under default config.
    let baseline = run_isolated(&[
        "edit",
        "insert-after",
        &doc_s,
        "--para",
        "p0",
        "--text",
        "Control paragraph",
        "--json",
    ]);
    assert!(baseline["sha256_after"].as_str().is_some());
    assert!(backup.exists(), "baseline write must create session backup");
    fs::remove_file(&backup).unwrap();

    // Global --no-backup works after or before the subcommand across non-CommitArgs, batch, and former CommitArgs commands.
    let script_path = dir.join("batch.json");
    fs::write(
        &script_path,
        r#"{"ops":[{"op":"replace_text","para":"p0","old":"Updated before","new":"Batch updated"}]}"#,
    )
    .unwrap();
    let script_s = script_path.to_string_lossy().to_string();

    let invocations: Vec<Vec<&str>> = vec![
        vec![
            "edit",
            "insert-after",
            &doc_s,
            "--para",
            "p0",
            "--text",
            "Inserted after",
            "--no-backup",
            "--json",
        ],
        vec![
            "edit",
            "insert-before",
            &doc_s,
            "--para",
            "p0",
            "--text",
            "Inserted before",
            "--no-backup",
            "--json",
        ],
        vec![
            "--no-backup",
            "edit",
            "delete-para",
            &doc_s,
            "--para",
            "p1",
            "--json",
        ],
        vec![
            "edit",
            "replace-text",
            &doc_s,
            "--para",
            "p0",
            "--old",
            "Inserted before",
            "--new",
            "Updated before",
            "--no-backup",
            "--json",
        ],
        vec![
            "batch",
            &doc_s,
            "--script",
            &script_s,
            "--no-backup",
            "--json",
        ],
        vec![
            "format",
            "para",
            &doc_s,
            "--all",
            "--space-after",
            "120tw",
            "--no-backup",
            "--json",
        ],
        vec![
            "sanitize",
            &doc_s,
            "--strip-rsids",
            "--keep-metadata",
            "--no-backup",
            "--json",
        ],
    ];

    for argv in &invocations {
        let rep = run_isolated(argv);
        assert!(
            rep["sha256_after"].as_str().is_some(),
            "expected sha256_after for {argv:?}, got {rep}"
        );
        assert!(
            !backup.exists(),
            "session backup must not be created for {argv:?}"
        );
    }
}

#[test]
fn tracked_property_changes_across_cli_mcp_and_batch() {
    let dir = TempDirGuard::create_unique("prop_change_cli_mcp_batch");
    let build_fixture_with_table = |path: &Path| {
        build_scoped_fixture(path);
        let mut pkg = DocxPackage::open(path).unwrap();
        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        let tbl_xml = concat!(
            r#"<w:tbl><w:tblPr><w:tblW w:w="5000" w:type="pct"/></w:tblPr>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>H1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>H2</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl>"#,
        );
        let updated = doc_xml.replacen("<w:sectPr", &format!("{tbl_xml}<w:sectPr"), 1);
        pkg.set_part_string("word/document.xml", &updated);
        save_plain(&mut pkg, path);
    };

    // 1. CLI format text/para/page/preset and table style/props with --track + --author
    let cli_doc = dir.join("cli_tracked.docx");
    build_fixture_with_table(&cli_doc);
    let cli_doc_s = cli_doc.to_str().unwrap();

    // Untracked by default: no *PrChange and no <w:trackRevisions/>
    run_wordx_json(&[
        "format",
        "text",
        cli_doc_s,
        "--all",
        "--color",
        "112233",
        "--no-backup",
        "--json",
    ]);
    {
        let pkg = DocxPackage::open(&cli_doc).unwrap();
        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        let settings_xml = pkg.read_part_string("word/settings.xml").unwrap();
        assert!(!doc_xml.contains("<w:rPrChange"));
        assert!(!settings_xml.contains("trackRevisions"));
    }

    // Tracked CLI format text, para, page, and table style/props
    run_wordx_json(&[
        "format",
        "text",
        cli_doc_s,
        "--all",
        "--color",
        "AA0000",
        "--track",
        "--author",
        "CliReviewer",
        "--no-backup",
        "--json",
    ]);
    run_wordx_json(&[
        "format",
        "para",
        cli_doc_s,
        "--all",
        "--align",
        "center",
        "--track",
        "--author",
        "CliReviewer",
        "--no-backup",
        "--json",
    ]);
    run_wordx_json(&[
        "format",
        "page",
        cli_doc_s,
        "--paper",
        "a4",
        "--track",
        "--author",
        "CliReviewer",
        "--no-backup",
        "--json",
    ]);
    run_wordx_json(&[
        "table",
        "style",
        cli_doc_s,
        "--table",
        "0",
        "--preset",
        "three-line",
        "--track",
        "--author",
        "CliReviewer",
        "--no-backup",
        "--json",
    ]);
    run_wordx_json(&[
        "table",
        "props",
        cli_doc_s,
        "--table",
        "0",
        "--rows",
        "0",
        "--shading",
        "EEEEEE",
        "--track",
        "--author",
        "CliReviewer",
        "--no-backup",
        "--json",
    ]);
    {
        let pkg = DocxPackage::open(&cli_doc).unwrap();
        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        let settings_xml = pkg.read_part_string("word/settings.xml").unwrap();
        assert!(doc_xml.contains("<w:rPrChange "));
        assert!(doc_xml.contains("<w:pPrChange "));
        assert!(doc_xml.contains("<w:sectPrChange "));
        assert!(doc_xml.contains("<w:tblPrChange "));
        assert!(doc_xml.contains("<w:trPrChange "));
        assert!(doc_xml.contains("<w:tcPrChange "));
        assert!(doc_xml.contains(r#"w:author="CliReviewer""#));
        assert!(settings_xml.contains("<w:trackRevisions/>"));
    }

    // review list + accept all round-trip via CLI
    let rev_list = run_wordx_json(&["review", "list", cli_doc_s, "--json"]);
    assert!(
        rev_list.as_array().is_some_and(|arr| !arr.is_empty()),
        "expected revisions in review list, got {rev_list}"
    );
    run_wordx_json(&["review", "accept-all", cli_doc_s, "--no-backup", "--json"]);
    let rev_after = run_wordx_json(&["review", "list", cli_doc_s, "--json"]);
    assert!(
        rev_after.as_array().is_some_and(|arr| arr.is_empty()),
        "expected 0 revisions after accept --all, got {rev_after}"
    );

    // 2. MCP wordx_format_apply + wordx_table with track=true
    let mcp_doc = dir.join("mcp_tracked.docx");
    build_fixture_with_table(&mcp_doc);
    let mcp_doc_s = mcp_doc.to_str().unwrap();
    let resps = run_mcp(
        &dir,
        &[
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "wordx_format_apply",
                    "arguments": {
                        "file": mcp_doc_s,
                        "target": "preset",
                        "preset": "nature-manuscript",
                        "track": true,
                        "author": "McpReviewer"
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "wordx_table_edit",
                    "arguments": {
                        "file": mcp_doc_s,
                        "action": "style",
                        "table": 0,
                        "preset": "grid",
                        "track": true,
                        "author": "McpReviewer"
                    }
                }
            }),
        ],
    );
    assert_eq!(resps.len(), 2);
    for resp in &resps {
        assert!(
            resp.get("error").is_none() && resp["result"]["isError"].as_bool() != Some(true),
            "MCP call failed: {resp}"
        );
    }
    {
        let pkg = DocxPackage::open(&mcp_doc).unwrap();
        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        let settings_xml = pkg.read_part_string("word/settings.xml").unwrap();
        assert!(doc_xml.contains("<w:rPrChange "));
        assert!(doc_xml.contains("<w:pPrChange "));
        assert!(doc_xml.contains("<w:sectPrChange "));
        assert!(doc_xml.contains("<w:tblPrChange "));
        assert!(doc_xml.contains(r#"w:author="McpReviewer""#));
        assert!(settings_xml.contains("<w:trackRevisions/>"));
    }

    // 3. Batch script with per-op track=true and author
    let batch_doc = dir.join("batch_tracked.docx");
    build_fixture_with_table(&batch_doc);
    let batch_script = dir.join("batch_ops.json");
    fs::write(
        &batch_script,
        serde_json::to_string_pretty(&json!({
            "ops": [
                { "op": "format_text", "all": true, "bold": true, "track": true, "author": "BatchEd" },
                { "op": "format_para", "all": true, "align": "right", "track": true, "author": "BatchEd" },
                { "op": "format_page", "paper": "a4", "track": true, "author": "BatchEd" },
                { "op": "table_style", "table": 0, "preset": "three-line", "track": true, "author": "BatchEd" },
                { "op": "table_props", "table": 0, "rows": [0], "shading": "DDDDDD", "track": true, "author": "BatchEd" }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    run_wordx_json(&[
        "batch",
        batch_doc.to_str().unwrap(),
        "--script",
        batch_script.to_str().unwrap(),
        "--no-backup",
        "--json",
    ]);
    {
        let pkg = DocxPackage::open(&batch_doc).unwrap();
        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        let settings_xml = pkg.read_part_string("word/settings.xml").unwrap();
        assert!(doc_xml.contains("<w:rPrChange "));
        assert!(doc_xml.contains("<w:pPrChange "));
        assert!(doc_xml.contains("<w:sectPrChange "));
        assert!(doc_xml.contains("<w:tblPrChange "));
        assert!(doc_xml.contains("<w:tcPrChange "));
        assert!(doc_xml.contains(r#"w:author="BatchEd""#));
        assert!(settings_xml.contains("<w:trackRevisions/>"));
    }
}
