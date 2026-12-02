use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use wordx_pkg::{DocxPackage, NewDocOptions, SaveOptions, create_new_docx};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn create_unique(tag: &str) -> Self {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "wordx_{tag}_{}_{}_{}",
            std::process::id(),
            nanos,
            seq
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    #[allow(dead_code)]
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl std::ops::Deref for TempDirGuard {
    type Target = std::path::Path;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<std::path::Path> for TempDirGuard {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temp_test_dir(tag: &str) -> TempDirGuard {
    TempDirGuard::create_unique(tag)
}

fn encode_utf8_bom(s: &str) -> Vec<u8> {
    let mut out = vec![0xEF, 0xBB, 0xBF];
    out.extend_from_slice(s.as_bytes());
    out
}

fn encode_utf16_le(s: &str) -> Vec<u8> {
    let mut out = vec![0xFF, 0xFE];
    for unit in s.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

fn encode_utf16_be(s: &str) -> Vec<u8> {
    let mut out = vec![0xFE, 0xFF];
    for unit in s.encode_utf16() {
        out.extend_from_slice(&unit.to_be_bytes());
    }
    out
}

fn run_mcp_cli(dir: &Path, read_only: bool, requests: &[Value]) -> Vec<Value> {
    let bin = env!("CARGO_BIN_EXE_wordx");
    let mut cmd = Command::new(bin);
    cmd.args(["mcp", "--allow-dir"]).arg(dir);
    if read_only {
        cmd.arg("--read-only");
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        for req in requests {
            let line = serde_json::to_string(req).unwrap();
            writeln!(stdin, "{line}").unwrap();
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

#[test]
fn cli_validate_and_mcp_readonly_guard_with_bom_and_utf16_parity() {
    let dir = temp_test_dir("mcp_ro_bom_validate");
    let valid_bom = dir.join("valid_bom.docx");
    let bad_utf16 = dir.join("bad_styles_utf16.docx");
    let hidden_doc = dir.join("hidden.docx");

    create_new_docx(&valid_bom, &NewDocOptions::default()).unwrap();
    {
        let mut pkg = DocxPackage::open(&valid_bom).unwrap();
        let ct = pkg.read_part_string("[Content_Types].xml").unwrap();
        let rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        let styles = pkg.read_part_string("word/styles.xml").unwrap();
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body><w:p><w:r><w:t>Sample paragraph alpha.</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
        );
        pkg.try_set_part_bytes("[Content_Types].xml", encode_utf8_bom(&ct))
            .unwrap();
        pkg.try_set_part_bytes("word/_rels/document.xml.rels", encode_utf16_le(&rels))
            .unwrap();
        pkg.try_set_part_bytes("word/document.xml", encode_utf16_le(doc))
            .unwrap();
        pkg.try_set_part_bytes("word/styles.xml", encode_utf16_be(&styles))
            .unwrap();
        pkg.save_atomic(
            &valid_bom,
            SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();
    }

    fs::copy(&valid_bom, &bad_utf16).unwrap();
    {
        let mut pkg = DocxPackage::open(&bad_utf16).unwrap();
        pkg.try_set_part_bytes("word/styles.xml", vec![0xFF, 0xFE, b'<', 0x00, b'w'])
            .unwrap();
        pkg.save_atomic(
            &bad_utf16,
            SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();
    }

    create_new_docx(&hidden_doc, &NewDocOptions::default()).unwrap();
    {
        let mut pkg = DocxPackage::open(&hidden_doc).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:body><w:p><w:r><w:t>Visible text. </w:t></w:r>"#,
                r#"<w:r><w:rPr><w:vanish/></w:rPr><w:t>Hidden note</w:t></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &hidden_doc,
            SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();
    }

    let bin = env!("CARGO_BIN_EXE_wordx");

    // 1. CLI parity: read, inspect, and validate all succeed on UTF-8-BOM / UTF-16LE / UTF-16BE .docx
    let out_read = Command::new(bin)
        .args(["read", "--format", "json"])
        .arg(&valid_bom)
        .output()
        .unwrap();
    assert!(
        out_read.status.success(),
        "wordx read failed: {}",
        String::from_utf8_lossy(&out_read.stderr)
    );
    assert!(String::from_utf8_lossy(&out_read.stdout).contains("Sample paragraph alpha."));

    let out_inspect = Command::new(bin)
        .args(["inspect", "--json"])
        .arg(&valid_bom)
        .output()
        .unwrap();
    assert!(
        out_inspect.status.success(),
        "wordx inspect failed: {}",
        String::from_utf8_lossy(&out_inspect.stderr)
    );

    let out_val_ok = Command::new(bin)
        .args(["validate", "--json"])
        .arg(&valid_bom)
        .output()
        .unwrap();
    assert_eq!(
        out_val_ok.status.code(),
        Some(0),
        "wordx validate failed: {}",
        String::from_utf8_lossy(&out_val_ok.stderr)
    );
    let val_ok_json: Value = serde_json::from_slice(&out_val_ok.stdout).unwrap();
    assert_eq!(val_ok_json["ok"], true);
    assert!(val_ok_json["part_errors"].as_array().unwrap().is_empty());

    // 2. CLI validate emits part_errors and ok == false on truncated UTF-16LE payload
    let out_val_bad = Command::new(bin)
        .args(["validate", "--json"])
        .arg(&bad_utf16)
        .output()
        .unwrap();
    assert!(!out_val_bad.status.success());
    let val_bad_json: Value = serde_json::from_slice(&out_val_bad.stdout).unwrap();
    assert_eq!(val_bad_json["ok"], false);
    let bad_errs = serde_json::to_string(&val_bad_json["part_errors"]).unwrap();
    assert!(
        bad_errs.contains("word/styles.xml") && bad_errs.contains("truncated UTF-16"),
        "unexpected part_errors: {bad_errs}"
    );

    // 3. Black-box MCP --read-only session
    let valid_s = valid_bom.display().to_string();
    let bad_s = bad_utf16.display().to_string();
    let hidden_s = hidden_doc.display().to_string();
    let ro_resps = run_mcp_cli(
        &dir,
        true,
        &[
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2024-11-05" } }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "wordx_validate", "arguments": { "file": &valid_s } } }),
            json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "wordx_validate", "arguments": { "file": &bad_s } } }),
            json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": { "name": "wordx_sanitize", "arguments": { "file": &hidden_s, "inspect_only": true } } }),
            json!({ "jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": { "name": "wordx_sanitize", "arguments": { "file": &hidden_s, "strip_hidden_text": true } } }),
            json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": "wordx_sanitize", "arguments": { "file": &hidden_s, "inspect_only": false, "strip_rsids": true } } }),
            json!({ "jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": { "name": "wordx_xref_sync", "arguments": { "file": &valid_s, "action": "list" } } }),
            json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": { "name": "wordx_xref_sync", "arguments": { "file": &valid_s, "action": "sync" } } }),
        ],
    );
    assert_eq!(ro_resps.len(), 9);
    assert_eq!(ro_resps[1]["result"]["tools"].as_array().unwrap().len(), 50);

    assert_eq!(ro_resps[2]["result"]["isError"], false, "{}", ro_resps[2]);
    let mcp_val_ok: Value = serde_json::from_str(
        ro_resps[2]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(mcp_val_ok["ok"], true);

    assert_eq!(ro_resps[3]["result"]["isError"], false, "{}", ro_resps[3]);
    let mcp_val_bad: Value = serde_json::from_str(
        ro_resps[3]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(mcp_val_bad["ok"], false);
    assert!(
        serde_json::to_string(&mcp_val_bad["part_errors"])
            .unwrap()
            .contains("word/styles.xml")
    );

    assert_eq!(ro_resps[4]["result"]["isError"], false, "{}", ro_resps[4]);
    for idx in [5usize, 6usize, 8usize] {
        assert_eq!(
            ro_resps[idx]["result"]["isError"], true,
            "{}",
            ro_resps[idx]
        );
        assert_eq!(
            ro_resps[idx]["result"]["structuredContent"]["code"], "PATH_DENIED",
            "{}",
            ro_resps[idx]
        );
    }
    assert_eq!(ro_resps[7]["result"]["isError"], false, "{}", ro_resps[7]);

    // 4. Black-box MCP read-write session: mutating wordx_sanitize invalidates doc_cache
    let rw_resps = run_mcp_cli(
        &dir,
        false,
        &[
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "wordx_read", "arguments": { "file": &hidden_s } } }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "wordx_sanitize", "arguments": { "file": &hidden_s, "strip_hidden_text": true } } }),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "wordx_read", "arguments": { "file": &hidden_s } } }),
        ],
    );
    assert_eq!(rw_resps.len(), 3);
    assert_eq!(rw_resps[0]["result"]["isError"], false);
    assert!(
        rw_resps[0]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Hidden note")
    );
    assert_eq!(rw_resps[1]["result"]["isError"], false, "{}", rw_resps[1]);
    assert_eq!(rw_resps[2]["result"]["isError"], false);
    assert!(
        !rw_resps[2]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Hidden note")
    );

    let _ = fs::remove_dir_all(&dir);
}
