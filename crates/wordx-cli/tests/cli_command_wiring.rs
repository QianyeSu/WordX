use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use wordx_pkg::{DocxPackage, NewDocOptions, SaveOptions, create_new_docx};
use wordx_span::escape_xml_text;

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

fn run_mcp(dir: &Path, requests: &[Value]) -> Vec<Value> {
    let bin = env!("CARGO_BIN_EXE_wordx");
    let mut child = Command::new(bin)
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

fn zotero_field_xml(citation_id: &str, items: Vec<Value>, placeholder: &str) -> String {
    let payload = json!({
        "citationID": citation_id,
        "properties": {
            "formattedCitation": placeholder,
            "plainCitation": placeholder,
            "noteIndex": 0
        },
        "citationItems": items,
        "schema": "https://github.com/citation-style-language/schema/raw/master/csl-citation.json"
    });
    let instr = escape_xml_text(&format!(" ADDIN ZOTERO_ITEM CSL_CITATION {payload} "));
    let disp = escape_xml_text(placeholder);
    format!(
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve">{instr}</w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>{disp}</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#
    )
}

#[test]
fn validate_treats_benign_ole_embeddings_as_advisory_pass_and_fails_vba_macros() {
    let dir = TempDirGuard::create_unique("cli_ole_validate");
    let ole_doc = dir.join("ole_only.docx");
    let vba_doc = dir.join("with_vba.docx");

    create_new_docx(&ole_doc, &NewDocOptions::default()).unwrap();
    {
        let mut pkg = DocxPackage::open(&ole_doc).unwrap();
        pkg.set_part_bytes(
            "word/embeddings/oleObject1.bin",
            vec![0xD0, 0xCF, 0x11, 0xE0],
        );
        let rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        let updated_rels = rels.replace(
            "</Relationships>",
            r#"<Relationship Id="rIdOle1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/oleObject" Target="embeddings/oleObject1.bin"/></Relationships>"#,
        );
        pkg.set_part_string("word/_rels/document.xml.rels", &updated_rels);
        let ct = pkg.read_part_string("[Content_Types].xml").unwrap();
        if !ct.contains(r#"Extension="bin""#) {
            pkg.set_part_string(
                "[Content_Types].xml",
                &ct.replace(
                    "</Types>",
                    r#"<Default Extension="bin" ContentType="application/vnd.openxmlformats-officedocument.oleObject"/></Types>"#,
                ),
            );
        }
        save_plain(&mut pkg, &ole_doc);
    }

    fs::copy(&ole_doc, &vba_doc).unwrap();
    {
        let mut pkg = DocxPackage::open(&vba_doc).unwrap();
        pkg.set_part_bytes("word/vbaProject.bin", vec![0x01, 0x02, 0x03, 0x04]);
        save_plain(&mut pkg, &vba_doc);
    }

    let bin = env!("CARGO_BIN_EXE_wordx");

    // 1. CLI validate (text) on benign oleObject1.bin -> exit 0 + advisory info
    let text_out = Command::new(bin)
        .args(["validate"])
        .arg(&ole_doc)
        .output()
        .unwrap();
    assert_eq!(
        text_out.status.code(),
        Some(0),
        "expected exit 0 for benign OLE embedding; stdout={} stderr={}",
        String::from_utf8_lossy(&text_out.stdout),
        String::from_utf8_lossy(&text_out.stderr)
    );
    let text_stdout = String::from_utf8_lossy(&text_out.stdout);
    assert!(text_stdout.contains("[OK]"), "stdout={text_stdout}");
    assert!(
        text_stdout.contains("OLE embedding"),
        "stdout={text_stdout}"
    );

    // 2. CLI validate --json on benign oleObject1.bin -> exit 0, ok=true, ole_embeddings > 0
    let json_out = Command::new(bin)
        .args(["validate", "--json"])
        .arg(&ole_doc)
        .output()
        .unwrap();
    assert_eq!(json_out.status.code(), Some(0));
    let val: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(val["ok"], true);
    assert_eq!(val["security_audit"]["is_clean"], true);
    assert_eq!(val["security_audit"]["macro_or_activex_parts"], 0);
    assert!(
        val["security_audit"]["ole_embeddings"].as_u64().unwrap() > 0,
        "val={val}"
    );
    assert!(
        val["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["kind"] == "ole_embeddings"),
        "expected ole_embeddings advisory warning: {val}"
    );

    // 3. CLI validate --json on word/vbaProject.bin -> exit 2, ok=false
    let vba_out = Command::new(bin)
        .args(["validate", "--json"])
        .arg(&vba_doc)
        .output()
        .unwrap();
    assert_eq!(vba_out.status.code(), Some(2));
    let vba_val: Value = serde_json::from_slice(&vba_out.stdout).unwrap();
    assert_eq!(vba_val["ok"], false);
    assert_eq!(vba_val["security_audit"]["is_clean"], false);
    assert!(
        vba_val["security_audit"]["macro_or_activex_parts"]
            .as_u64()
            .unwrap()
            > 0
    );

    // 4. MCP tools/list (exact 51 tools) + wordx_validate parity
    let resps = run_mcp(
        &dir,
        &[
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": ole_doc.display().to_string() } }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": vba_doc.display().to_string() } }
            }),
        ],
    );
    assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 51);

    let mcp_ole: Value =
        serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(mcp_ole["ok"], true);
    assert_eq!(mcp_ole["security_audit"]["is_clean"], true);
    assert!(
        mcp_ole["security_audit"]["ole_embeddings"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(
        mcp_ole["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["kind"] == "ole_embeddings")
    );

    let mcp_vba: Value =
        serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(mcp_vba["ok"], false);
    assert_eq!(mcp_vba["security_audit"]["is_clean"], false);
    assert!(
        mcp_vba["security_audit"]["macro_or_activex_parts"]
            .as_u64()
            .unwrap()
            > 0
    );
}

#[test]
fn format_toc_populate_refreshes_existing_sdt_toc_with_cover_table_at_p0_without_duplicating() {
    let dir = TempDirGuard::create_unique("cli_toc_refresh");
    let cli_doc = dir.join("cover_sdt_toc.docx");
    let mcp_doc = dir.join("cover_sdt_toc_mcp.docx");

    create_new_docx(&cli_doc, &NewDocOptions::default()).unwrap();
    {
        let mut pkg = DocxPackage::open(&cli_doc).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cover Title</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                r#"<w:sdt><w:sdtPr><w:id w:val="101"/><w:docPartObj><w:docPartGallery w:val="Table of Contents"/><w:docPartUnique/></w:docPartObj></w:sdtPr><w:sdtContent>"#,
                r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \o "1-3" \h \z \u </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Stale Entry</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                r#"</w:sdtContent></w:sdt>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>1 Introduction</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>1.1 Background</w:t></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
        );
        save_plain(&mut pkg, &cli_doc);
    }
    fs::copy(&cli_doc, &mcp_doc).unwrap();

    let bin = env!("CARGO_BIN_EXE_wordx");
    let out = Command::new(bin)
        .args(["format", "toc", "--populate", "--json"])
        .arg(&cli_doc)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "format toc failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cli_val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(cli_val["refreshed_existing"], true, "cli_val={cli_val}");
    assert_eq!(cli_val["populated"], true);
    assert!(cli_val["entries_populated"].as_u64().unwrap() >= 2);

    let after_pkg = DocxPackage::open(&cli_doc).unwrap();
    let doc_xml = after_pkg.read_part_string("word/document.xml").unwrap();
    assert_eq!(
        doc_xml.matches("TOC \\o").count(),
        1,
        "TOC must not duplicate"
    );
    assert!(doc_xml.contains("1 Introduction"));
    assert!(doc_xml.contains("1.1 Background"));
    assert!(!doc_xml.contains("Stale Entry"));

    // MCP wordx_format_apply (target="toc", no after) also refreshes in place and keeps 51 tools
    let resps = run_mcp(
        &dir,
        &[
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "wordx_format_apply",
                    "arguments": {
                        "file": mcp_doc.display().to_string(),
                        "target": "toc",
                        "kind": "toc",
                        "populate": true
                    }
                }
            }),
        ],
    );
    assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 51);
    let mcp_toc: Value =
        serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        mcp_toc["report"]["refreshed_existing"], true,
        "mcp_toc={mcp_toc}"
    );
    assert!(mcp_toc["report"]["entries_populated"].as_u64().unwrap() >= 2);
}

#[test]
fn cite_unlink_json_and_export_bib_dedup_warnings_and_50_mcp_tools() {
    let dir = TempDirGuard::create_unique("cli_cite_unlink_export");
    let cite_doc = dir.join("cited.docx");
    let unlinked_doc = dir.join("unlinked.docx");

    create_new_docx(&cite_doc, &NewDocOptions::default()).unwrap();
    {
        let mut pkg = DocxPackage::open(&cite_doc).unwrap();
        let ct = pkg.read_part_string("[Content_Types].xml").unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            &ct.replace(
                "</Types>",
                r#"<Override PartName="/docProps/custom.xml" ContentType="application/vnd.openxmlformats-officedocument.custom-properties+xml"/></Types>"#,
            ),
        );
        let rr = pkg.read_part_string("_rels/.rels").unwrap();
        pkg.set_part_string(
            "_rels/.rels",
            &rr.replace(
                "</Relationships>",
                r#"<Relationship Id="rIdC" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/custom-properties" Target="docProps/custom.xml"/></Relationships>"#,
            ),
        );
        pkg.set_part_string(
            "docProps/custom.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes"><property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="ZOTERO_PREF_1"><vt:lpwstr>x</vt:lpwstr></property></Properties>"#,
        );

        let f1 = zotero_field_xml(
            "c1",
            vec![json!({
                "id": 101,
                "uris": ["http://zotero.org/users/1/items/KEYA1111"],
                "itemData": {
                    "id": 101,
                    "type": "article-journal",
                    "title": "Synthetic Ocean Study",
                    "DOI": "10.1000/synthetic-doi-1",
                    "author": [{"family": "Alpha", "given": "A."}],
                    "issued": {"date-parts": [[2024]]}
                }
            })],
            "(Alpha, 2024)",
        );
        let f2 = zotero_field_xml(
            "c2",
            vec![json!({
                "id": 102,
                "uris": ["http://zotero.org/users/1/items/KEYB2222"],
                "itemData": {
                    "id": 102,
                    "type": "article-journal",
                    "title": "Synthetic Ocean Study",
                    "DOI": "https://doi.org/10.1000/synthetic-doi-1",
                    "author": [{"family": "Alpha", "given": "A."}],
                    "issued": {"date-parts": [[2024]]}
                }
            })],
            "(Alpha, 2024)",
        );

        pkg.set_part_string(
            "word/document.xml",
            &format!(
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                    r#"<w:p><w:bookmarkStart w:id="1" w:name="ZOTERO_BREF_abc"/>{f1}<w:bookmarkEnd w:id="1"/></w:p>"#,
                    r#"<w:p>{f2}</w:p>"#,
                    r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
                ),
                f1 = f1,
                f2 = f2,
            ),
        );
        save_plain(&mut pkg, &cite_doc);
    }

    let bin = env!("CARGO_BIN_EXE_wordx");

    // 1. cite export-bib --json surfaces duplicates_collapsed and warnings
    let export_out = Command::new(bin)
        .args(["cite", "export-bib", "--format", "bib", "--json"])
        .arg(&cite_doc)
        .output()
        .unwrap();
    assert_eq!(
        export_out.status.code(),
        Some(0),
        "export-bib failed: stderr={}",
        String::from_utf8_lossy(&export_out.stderr)
    );
    let exp_val: Value = serde_json::from_slice(&export_out.stdout).unwrap();
    assert_eq!(exp_val["unique_entries"], 1, "exp_val={exp_val}");
    assert_eq!(exp_val["duplicates_collapsed"], 1, "exp_val={exp_val}");
    let warns = exp_val["warnings"].as_array().unwrap();
    assert!(!warns.is_empty(), "expected dedup warning in {exp_val}");
    assert!(
        warns
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("KEYA1111")
                && w.as_str().unwrap_or("").contains("KEYB2222")),
        "expected both collapsed keys in warnings: {exp_val}"
    );

    // 2. cite export-bib stdout mode keeps .bib on stdout and prints dedup warning to stderr
    let export_txt = Command::new(bin)
        .args(["cite", "export-bib", "--format", "bib"])
        .arg(&cite_doc)
        .output()
        .unwrap();
    assert_eq!(export_txt.status.code(), Some(0));
    let bib_stdout = String::from_utf8_lossy(&export_txt.stdout);
    let bib_stderr = String::from_utf8_lossy(&export_txt.stderr);
    assert!(bib_stdout.contains("@article{"), "stdout={bib_stdout}");
    assert!(
        bib_stderr.contains("KEYA1111") && bib_stderr.contains("KEYB2222"),
        "stderr={bib_stderr}"
    );

    // 3. cite unlink --json verifies exact schema keys
    let unlink_out = Command::new(bin)
        .args(["cite", "unlink", "--kinds", "zotero", "--json", "-o"])
        .arg(&unlinked_doc)
        .arg(&cite_doc)
        .output()
        .unwrap();
    assert_eq!(
        unlink_out.status.code(),
        Some(0),
        "cite unlink failed: stderr={}",
        String::from_utf8_lossy(&unlink_out.stderr)
    );
    let unl_val: Value = serde_json::from_slice(&unlink_out.stdout).unwrap();
    assert_eq!(unl_val["fields_unlinked"], 2, "unl_val={unl_val}");
    assert_eq!(unl_val["sdt_unlinked"], 0);
    assert_eq!(unl_val["bookmarks_unlinked"], 1);
    assert_eq!(unl_val["prefs_removed"], 1);
    assert_eq!(unl_val["dry_run"], false);
    assert_eq!(unl_val["kinds"], "zotero");
    assert_eq!(
        unl_val["destination"].as_str().unwrap(),
        unlinked_doc.display().to_string()
    );
}

#[test]
fn figure_and_table_xref_cli_preserves_text_json_and_validation_messages() {
    let dir = TempDirGuard::create_unique("cli_xref_parity");
    let doc = dir.join("manuscript.docx");
    create_new_docx(&doc, &NewDocOptions::default()).unwrap();
    {
        let mut pkg = DocxPackage::open(&doc).unwrap();
        let xml = pkg.read_part_string("word/document.xml").unwrap();
        let body_insert = concat!(
            "<w:p><w:r><w:t>Figure 2. First figure caption.</w:t></w:r></w:p>",
            "<w:p><w:r><w:t>See Figure 2 and Table 2 for details.</w:t></w:r></w:p>",
            "<w:p><w:r><w:t>Table 2. First table caption.</w:t></w:r></w:p>",
            "<w:tbl><w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"
        );
        let updated = xml.replace("<w:sectPr", &format!("{body_insert}<w:sectPr"));
        pkg.set_part_string("word/document.xml", &updated);
        save_plain(&mut pkg, &doc);
    }

    let bin = env!("CARGO_BIN_EXE_wordx");

    let fig_sync_txt = Command::new(bin)
        .args(["figure", "sync", "--dry-run"])
        .arg(&doc)
        .output()
        .unwrap();
    assert!(fig_sync_txt.status.success());
    let fig_sync_stdout = String::from_utf8_lossy(&fig_sync_txt.stdout);
    assert!(
        fig_sync_stdout.contains("[DRY-RUN] Synced Main scope ("),
        "stdout={fig_sync_stdout}"
    );
    assert!(
        fig_sync_stdout.contains("figure(s),"),
        "stdout={fig_sync_stdout}"
    );

    let tbl_sync_txt = Command::new(bin)
        .args(["table", "sync", "--dry-run"])
        .arg(&doc)
        .output()
        .unwrap();
    assert!(tbl_sync_txt.status.success());
    let tbl_sync_stdout = String::from_utf8_lossy(&tbl_sync_txt.stdout);
    assert!(
        tbl_sync_stdout.contains("[DRY-RUN] Synced Main table scope ("),
        "stdout={tbl_sync_stdout}"
    );
    assert!(
        tbl_sync_stdout.contains("table(s),"),
        "stdout={tbl_sync_stdout}"
    );

    let fig_sync_json = Command::new(bin)
        .args(["figure", "sync", "--dry-run", "--json"])
        .arg(&doc)
        .output()
        .unwrap();
    assert!(fig_sync_json.status.success());
    let fig_sync_val: Value = serde_json::from_slice(&fig_sync_json.stdout).unwrap();
    assert_eq!(fig_sync_val["scope"], "main");
    assert_eq!(fig_sync_val["figures_detected"], 1);
    assert_eq!(fig_sync_val["replacements"], 2);

    let tbl_sync_json = Command::new(bin)
        .args(["table", "sync", "--dry-run", "--json"])
        .arg(&doc)
        .output()
        .unwrap();
    assert!(tbl_sync_json.status.success());
    let tbl_sync_val: Value = serde_json::from_slice(&tbl_sync_json.stdout).unwrap();
    assert_eq!(tbl_sync_val["scope"], "main");
    assert_eq!(tbl_sync_val["tables_detected"], 1);
    assert_eq!(tbl_sync_val["replacements"], 2);

    let fig_link_txt = Command::new(bin)
        .args(["figure", "link", "--dry-run"])
        .arg(&doc)
        .output()
        .unwrap();
    assert!(fig_link_txt.status.success());
    let fig_link_stdout = String::from_utf8_lossy(&fig_link_txt.stdout);
    assert!(
        fig_link_stdout.contains("caption SEQ field(s) and")
            && !fig_link_stdout.contains("table caption SEQ field(s)"),
        "stdout={fig_link_stdout}"
    );

    let tbl_link_txt = Command::new(bin)
        .args(["table", "link", "--dry-run"])
        .arg(&doc)
        .output()
        .unwrap();
    assert!(tbl_link_txt.status.success());
    let tbl_link_stdout = String::from_utf8_lossy(&tbl_link_txt.stdout);
    assert!(
        tbl_link_stdout.contains("table caption SEQ field(s) and"),
        "stdout={tbl_link_stdout}"
    );

    for sub in ["figure", "table"] {
        let bad_reorder = Command::new(bin)
            .args([sub, "reorder", "--dry-run"])
            .arg(&doc)
            .output()
            .unwrap();
        assert!(!bad_reorder.status.success());
        let stderr = String::from_utf8_lossy(&bad_reorder.stderr);
        assert!(
            stderr
                .contains("specify at least one of --order <comma-list> or --delete <comma-list>"),
            "sub={sub} stderr={stderr}"
        );
    }
}
