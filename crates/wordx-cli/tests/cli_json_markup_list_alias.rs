use std::process::Command;

use wordx_pkg::{DocxPackage, NewDocOptions, SaveOptions, create_new_docx};

mod common;
use common::TempDirGuard;

fn write_fixture_doc(path: &std::path::Path, body_xml: &str) {
    create_new_docx(path, &NewDocOptions::default()).unwrap();
    let mut pkg = DocxPackage::open(path).unwrap();
    let doc_xml = format!(
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            "{}",
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
        ),
        body_xml
    );
    pkg.set_part_string("word/document.xml", &doc_xml);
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

fn read_doc_xml(path: &std::path::Path) -> String {
    let pkg = DocxPackage::open(path).unwrap();
    pkg.read_part_string("word/document.xml").unwrap()
}

fn parse_stderr_json_error(stderr: &[u8]) -> serde_json::Value {
    let text = String::from_utf8_lossy(stderr);
    serde_json::from_str(text.trim())
        .unwrap_or_else(|e| panic!("expected valid JSON error on stderr, got {text:?}: {e}"))
}

#[test]
fn global_json_read_format_parity_and_conflict_rejection() {
    let dir = TempDirGuard::create_unique("global_json_read");
    let doc = dir.join("sample.docx");
    write_fixture_doc(
        &doc,
        concat!(
            r#"<w:p><w:r><w:t>Intro paragraph</w:t></w:r></w:p>"#,
            r#"<w:tbl>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>Header A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Header B</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>Val 1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Val 2</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl>"#,
        ),
    );
    let bin = env!("CARGO_BIN_EXE_wordx");

    // wordx read --json matches wordx read --format json
    let read_json = Command::new(bin)
        .args(["read", "--json"])
        .arg(&doc)
        .output()
        .unwrap();
    assert_eq!(read_json.status.code(), Some(0));
    let read_fmt = Command::new(bin)
        .args(["read", "--format", "json"])
        .arg(&doc)
        .output()
        .unwrap();
    assert_eq!(read_fmt.status.code(), Some(0));
    assert_eq!(read_json.stdout, read_fmt.stdout);
    let _: serde_json::Value = serde_json::from_slice(&read_json.stdout).unwrap();

    // wordx table read --json matches wordx table read --format json
    let tbl_json = Command::new(bin)
        .args(["table", "read", "--json"])
        .arg(&doc)
        .output()
        .unwrap();
    assert_eq!(tbl_json.status.code(), Some(0));
    let tbl_fmt = Command::new(bin)
        .args(["table", "read", "--format", "json"])
        .arg(&doc)
        .output()
        .unwrap();
    assert_eq!(tbl_fmt.status.code(), Some(0));
    assert_eq!(tbl_json.stdout, tbl_fmt.stdout);
    let _: serde_json::Value = serde_json::from_slice(&tbl_json.stdout).unwrap();

    // Conflicting --json and --format md rejected with JSON error on stderr and exit 1
    let read_conflict = Command::new(bin)
        .args(["read", "--json", "--format", "md"])
        .arg(&doc)
        .output()
        .unwrap();
    assert_eq!(read_conflict.status.code(), Some(1));
    let err_obj = parse_stderr_json_error(&read_conflict.stderr);
    assert_eq!(err_obj["exit_code"], 1);
    assert!(err_obj["error"].as_str().is_some_and(|s| !s.is_empty()));

    let tbl_conflict = Command::new(bin)
        .args(["table", "read", "--json", "--format", "md"])
        .arg(&doc)
        .output()
        .unwrap();
    assert_eq!(tbl_conflict.status.code(), Some(1));
    let tbl_err = parse_stderr_json_error(&tbl_conflict.stderr);
    assert_eq!(tbl_err["exit_code"], 1);
}

#[test]
fn table_and_comments_mutators_emit_write_json_with_sha256_hashes() {
    let dir = TempDirGuard::create_unique("mutator_write_json");
    let doc = dir.join("mutators.docx");
    write_fixture_doc(
        &doc,
        concat!(
            r#"<w:p><w:r><w:t>□ Confirm protocol</w:t></w:r></w:p>"#,
            r#"<w:tbl>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>Col 1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Col 2</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl>"#,
        ),
    );
    let bin = env!("CARGO_BIN_EXE_wordx");

    // 1. table set-cell --json
    let out_sc = Command::new(bin)
        .args([
            "table",
            "set-cell",
            "--no-backup",
            "--row",
            "1",
            "--col",
            "0",
            "--text",
            "Updated",
            "--json",
        ])
        .arg(&doc)
        .output()
        .unwrap();
    assert_eq!(
        out_sc.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out_sc.stderr)
    );
    let sc_json: serde_json::Value = serde_json::from_slice(&out_sc.stdout).unwrap();
    assert!(sc_json["sha256_before"].is_string());
    assert!(sc_json["sha256_after"].is_string());
    assert_ne!(sc_json["sha256_before"], sc_json["sha256_after"]);

    // 2. table append-row --json
    let out_ar = Command::new(bin)
        .args([
            "table",
            "append-row",
            "--no-backup",
            "--cells",
            "C|D",
            "--json",
        ])
        .arg(&doc)
        .output()
        .unwrap();
    assert_eq!(
        out_ar.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out_ar.stderr)
    );
    let ar_json: serde_json::Value = serde_json::from_slice(&out_ar.stdout).unwrap();
    assert!(ar_json["sha256_before"].is_string());
    assert!(ar_json["sha256_after"].is_string());
    assert_ne!(ar_json["sha256_before"], ar_json["sha256_after"]);

    // 3. table checkbox --json
    let out_cb = Command::new(bin)
        .args([
            "table",
            "checkbox",
            "--no-backup",
            "--label",
            "Confirm protocol",
            "--checked",
            "true",
            "--json",
        ])
        .arg(&doc)
        .output()
        .unwrap();
    assert_eq!(
        out_cb.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out_cb.stderr)
    );
    let cb_json: serde_json::Value = serde_json::from_slice(&out_cb.stdout).unwrap();
    assert!(cb_json["sha256_before"].is_string());
    assert!(cb_json["sha256_after"].is_string());
    assert_ne!(cb_json["sha256_before"], cb_json["sha256_after"]);

    // 4. comments add, then comments strip --json
    let out_add = Command::new(bin)
        .args([
            "comments",
            "add",
            "--no-backup",
            "--para",
            "p0",
            "--text",
            "Review note",
            "--json",
        ])
        .arg(&doc)
        .output()
        .unwrap();
    assert_eq!(
        out_add.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out_add.stderr)
    );

    let out_strip = Command::new(bin)
        .args(["comments", "strip", "--no-backup", "--json"])
        .arg(&doc)
        .output()
        .unwrap();
    assert_eq!(
        out_strip.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out_strip.stderr)
    );
    let strip_json: serde_json::Value = serde_json::from_slice(&out_strip.stdout).unwrap();
    assert!(strip_json["stripped_markers"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(strip_json["dry_run"], false);
    assert!(strip_json["sha256_before"].is_string());
    assert!(strip_json["sha256_after"].is_string());
    assert_ne!(strip_json["sha256_before"], strip_json["sha256_after"]);
}

#[test]
fn table_edits_parse_markdown_by_default_respect_plain_and_accept_hidden_markup() {
    let dir = TempDirGuard::create_unique("table_markup_defaults");
    let base_table = concat!(
        r#"<w:tbl>"#,
        r#"<w:tr><w:tc><w:p><w:r><w:t>H1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>H2</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"<w:tr><w:tc><w:p><w:r><w:t>R1C1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>R1C2</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"</w:tbl>"#,
    );
    let bin = env!("CARGO_BIN_EXE_wordx");

    // Default (no --markup): parses **bold** into <w:b/> across set-cell, append-row, insert-row
    let doc_default = dir.join("default.docx");
    write_fixture_doc(&doc_default, base_table);

    let r1 = Command::new(bin)
        .args([
            "table",
            "set-cell",
            "--no-backup",
            "--row",
            "1",
            "--col",
            "0",
            "--text",
            "**BoldCell**",
        ])
        .arg(&doc_default)
        .output()
        .unwrap();
    assert_eq!(r1.status.code(), Some(0));

    let r2 = Command::new(bin)
        .args([
            "table",
            "append-row",
            "--no-backup",
            "--cells",
            "**BoldAppend**|plain",
        ])
        .arg(&doc_default)
        .output()
        .unwrap();
    assert_eq!(r2.status.code(), Some(0));

    let r3 = Command::new(bin)
        .args([
            "table",
            "insert-row",
            "--no-backup",
            "--before-row",
            "1",
            "--cells",
            "**BoldInsert**|plain",
        ])
        .arg(&doc_default)
        .output()
        .unwrap();
    assert_eq!(r3.status.code(), Some(0));

    let xml_default = read_doc_xml(&doc_default);
    assert!(xml_default.contains("<w:b/>"));
    assert!(xml_default.contains("BoldCell"));
    assert!(xml_default.contains("BoldAppend"));
    assert!(xml_default.contains("BoldInsert"));
    assert!(!xml_default.contains("**BoldCell**"));
    assert!(!xml_default.contains("**BoldAppend**"));
    assert!(!xml_default.contains("**BoldInsert**"));

    // With --plain: preserves literal **bold** without <w:b/>
    let doc_plain = dir.join("plain.docx");
    write_fixture_doc(&doc_plain, base_table);

    for args in [
        vec![
            "table",
            "set-cell",
            "--no-backup",
            "--row",
            "1",
            "--col",
            "0",
            "--text",
            "**LitCell**",
            "--plain",
        ],
        vec![
            "table",
            "append-row",
            "--no-backup",
            "--cells",
            "**LitAppend**|x",
            "--plain",
        ],
        vec![
            "table",
            "insert-row",
            "--no-backup",
            "--before-row",
            "1",
            "--cells",
            "**LitInsert**|x",
            "--plain",
        ],
    ] {
        let out = Command::new(bin)
            .args(args)
            .arg(&doc_plain)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0));
    }
    let xml_plain = read_doc_xml(&doc_plain);
    assert!(!xml_plain.contains("<w:b/>"));
    assert!(xml_plain.contains("**LitCell**"));
    assert!(xml_plain.contains("**LitAppend**"));
    assert!(xml_plain.contains("**LitInsert**"));

    // With hidden --markup compatibility flag: succeeds and parses **bold**
    let doc_compat = dir.join("compat.docx");
    write_fixture_doc(&doc_compat, base_table);
    for args in [
        vec![
            "table",
            "set-cell",
            "--no-backup",
            "--row",
            "1",
            "--col",
            "0",
            "--text",
            "**CompatCell**",
            "--markup",
        ],
        vec![
            "table",
            "append-row",
            "--no-backup",
            "--cells",
            "**CompatAppend**|x",
            "--markup",
        ],
        vec![
            "table",
            "insert-row",
            "--no-backup",
            "--before-row",
            "1",
            "--cells",
            "**CompatInsert**|x",
            "--markup",
        ],
    ] {
        let out = Command::new(bin)
            .args(args)
            .arg(&doc_compat)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0));
    }
    let xml_compat = read_doc_xml(&doc_compat);
    assert!(xml_compat.contains("<w:b/>"));
    assert!(!xml_compat.contains("**CompatCell**"));
}

#[test]
fn list_alias_matches_ls_and_json_errors_preserve_semantic_exit_codes() {
    let dir = TempDirGuard::create_unique("list_alias_and_json_errors");
    let doc = dir.join("lists_and_lint.docx");
    write_fixture_doc(
        &doc,
        r#"<w:p><w:r><w:t>Data from 1990-2020.</w:t></w:r></w:p>"#,
    );
    let bin = env!("CARGO_BIN_EXE_wordx");

    // Add a list so `list list` and `list ls` have real items to report
    let add_out = Command::new(bin)
        .args([
            "list",
            "add",
            "--no-backup",
            "--kind",
            "decimal",
            "--items",
            "First|Second",
            "--json",
        ])
        .arg(&doc)
        .output()
        .unwrap();
    assert_eq!(add_out.status.code(), Some(0));

    let list_ls = Command::new(bin)
        .args(["list", "ls", "--json"])
        .arg(&doc)
        .output()
        .unwrap();
    assert_eq!(list_ls.status.code(), Some(0));
    let list_alias = Command::new(bin)
        .args(["list", "list", "--json"])
        .arg(&doc)
        .output()
        .unwrap();
    assert_eq!(list_alias.status.code(), Some(0));
    assert_eq!(list_ls.stdout, list_alias.stdout);
    let _: serde_json::Value = serde_json::from_slice(&list_alias.stdout).unwrap();

    // JSON error exit 1: missing file via --json
    let missing_json = Command::new(bin)
        .args(["read", "--json"])
        .arg(dir.join("missing.docx"))
        .output()
        .unwrap();
    assert_eq!(missing_json.status.code(), Some(1));
    let err1 = parse_stderr_json_error(&missing_json.stderr);
    assert_eq!(err1["exit_code"], 1);
    assert!(err1["error"].as_str().is_some_and(|s| !s.is_empty()));

    // JSON error exit 1: missing file via --format json
    let missing_fmt = Command::new(bin)
        .args(["read", "--format", "json"])
        .arg(dir.join("missing.docx"))
        .output()
        .unwrap();
    assert_eq!(missing_fmt.status.code(), Some(1));
    let err_fmt = parse_stderr_json_error(&missing_fmt.stderr);
    assert_eq!(err_fmt["exit_code"], 1);

    // JSON error exit 1: clap parse failure with --json
    let parse_fail = Command::new(bin)
        .args(["table", "set-cell", "--json"])
        .output()
        .unwrap();
    assert_eq!(parse_fail.status.code(), Some(1));
    let err_parse = parse_stderr_json_error(&parse_fail.stderr);
    assert_eq!(err_parse["exit_code"], 1);

    // JSON error exit 2: lint --fail-on warning --json preserves stdout JSON report and stderr JSON error
    let lint_fail = Command::new(bin)
        .args([
            "lint",
            "--profile",
            "academic",
            "--fail-on",
            "warning",
            "--json",
        ])
        .arg(&doc)
        .output()
        .unwrap();
    assert_eq!(lint_fail.status.code(), Some(2));
    let _: serde_json::Value = serde_json::from_slice(&lint_fail.stdout).unwrap();
    let err2 = parse_stderr_json_error(&lint_fail.stderr);
    assert_eq!(err2["exit_code"], 2);

    // JSON error exit 3: --if-match SHA-256 mismatch with --json
    let sha_fail = Command::new(bin)
        .args([
            "edit",
            "replace-text",
            "--para",
            "p0",
            "--old",
            "1990-2020",
            "--new",
            "1990\u{2013}2020",
            "--if-match",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "--json",
        ])
        .arg(&doc)
        .output()
        .unwrap();
    assert_eq!(sha_fail.status.code(), Some(3));
    let err3 = parse_stderr_json_error(&sha_fail.stderr);
    assert_eq!(err3["exit_code"], 3);

    // --help still exits 0 even if --json is passed
    let help_out = Command::new(bin)
        .args(["read", "--json", "--help"])
        .output()
        .unwrap();
    assert_eq!(help_out.status.code(), Some(0));
}
