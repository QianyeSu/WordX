use std::fs;
use std::process::Command;

use wordx_pkg::{DocxPackage, NewDocOptions, SaveOptions, create_new_docx};

mod common;
use common::TempDirGuard;

#[test]
fn cli_returns_semantic_exit_codes_0_1_2_3_and_check_dir_scans_bounded() {
    let dir = TempDirGuard::create_unique("exit_codes");
    let sub = dir.join("sub");
    fs::create_dir_all(&sub).unwrap();

    let clean = dir.join("clean.docx");
    let warn_doc = sub.join("warn.docx");
    let lock_doc = dir.join("~$clean.docx");
    create_new_docx(&clean, &NewDocOptions::default()).unwrap();
    create_new_docx(&warn_doc, &NewDocOptions::default()).unwrap();
    fs::write(&lock_doc, b"word-lock-junk").unwrap();

    // Inject an academic lint warning (W005 year hyphen) into warn_doc.
    let mut pkg = DocxPackage::open(&warn_doc).unwrap();
    pkg.set_part_string(
        "word/document.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Data from 1990-2020.</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
        ),
    );
    pkg.save_atomic(
        &warn_doc,
        SaveOptions {
            session_backup: false,
            strip_quarantine: false,
            expected_sha256: None,
        },
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_wordx");

    // Exit code 0: clean validate + lint with default --fail-on none
    let out_ok = Command::new(bin)
        .args(["validate", "--json"])
        .arg(&clean)
        .output()
        .unwrap();
    assert_eq!(out_ok.status.code(), Some(0));

    let out_lint_default = Command::new(bin)
        .args(["lint", "--profile", "academic"])
        .arg(&warn_doc)
        .output()
        .unwrap();
    assert_eq!(out_lint_default.status.code(), Some(0));

    // Exit code 1: runtime/I-O error (missing file)
    let out_missing = Command::new(bin)
        .args(["validate"])
        .arg(dir.join("does_not_exist.docx"))
        .output()
        .unwrap();
    assert_eq!(out_missing.status.code(), Some(1));

    // Exit code 4: CLI usage/argument parse error (unknown flag)
    let out_usage = Command::new(bin)
        .args(["--definitely-not-a-flag"])
        .output()
        .unwrap();
    assert_eq!(out_usage.status.code(), Some(4));

    // Root --help documents semantic exit codes 0, 1, 2, 3, and 4
    let out_help = Command::new(bin).args(["--help"]).output().unwrap();
    assert_eq!(out_help.status.code(), Some(0));
    let help_stdout = String::from_utf8_lossy(&out_help.stdout);
    for code in ["0", "1", "2", "3", "4"] {
        assert!(
            help_stdout.contains(&format!("  {code}  ")),
            "--help missing exit code {code}: {help_stdout}"
        );
    }

    // Exit code 2: lint --fail-on warning & validate --strict on unused media
    let out_lint_warn = Command::new(bin)
        .args(["lint", "--profile", "academic", "--fail-on", "warning"])
        .arg(&warn_doc)
        .output()
        .unwrap();
    assert_eq!(out_lint_warn.status.code(), Some(2));

    let out_lint_err_ok = Command::new(bin)
        .args(["lint", "--profile", "academic", "--fail-on", "error"])
        .arg(&warn_doc)
        .output()
        .unwrap();
    assert_eq!(out_lint_err_ok.status.code(), Some(0));

    let mut strict_pkg = DocxPackage::open(&clean).unwrap();
    strict_pkg.set_part_bytes("word/media/unused.png", b"\x89PNG\r\n\x1a\n".to_vec());
    let ct_xml = strict_pkg.read_part_string("[Content_Types].xml").unwrap();
    if !ct_xml.contains(r#"Extension="png""#) {
        let updated_ct = ct_xml.replace(
            "</Types>",
            r#"<Default Extension="png" ContentType="image/png"/></Types>"#,
        );
        strict_pkg.set_part_string("[Content_Types].xml", &updated_ct);
    }
    let strict_doc = dir.join("strict_warn.docx");
    strict_pkg
        .save_atomic(
            &strict_doc,
            SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();
    let out_val_nonstrict = Command::new(bin)
        .args(["validate"])
        .arg(&strict_doc)
        .output()
        .unwrap();
    assert_eq!(out_val_nonstrict.status.code(), Some(0));
    let out_val_strict = Command::new(bin)
        .args(["validate", "--strict"])
        .arg(&strict_doc)
        .output()
        .unwrap();
    assert_eq!(out_val_strict.status.code(), Some(2));
    let _ = fs::remove_file(&strict_doc);

    // Exit code 3: --if-match SHA-256 mismatch
    let out_conflict = Command::new(bin)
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
        ])
        .arg(&warn_doc)
        .output()
        .unwrap();
    assert_eq!(out_conflict.status.code(), Some(3));

    // check-dir non-recursive (skips ~$clean.docx and sub/warn.docx) -> exit 0
    let out_cd_shallow = Command::new(bin)
        .args([
            "check-dir",
            "--profile",
            "academic",
            "--fail-on",
            "warning",
            "--json",
        ])
        .arg(&*dir)
        .output()
        .unwrap();
    assert_eq!(out_cd_shallow.status.code(), Some(0));
    let cd_shallow: serde_json::Value = serde_json::from_slice(&out_cd_shallow.stdout).unwrap();
    assert_eq!(cd_shallow["total_files"], 1);
    assert_eq!(cd_shallow["passed_files"], 1);

    // check-dir recursive with --fail-on warning -> exit 2
    let out_cd_rec = Command::new(bin)
        .args([
            "check-dir",
            "--profile",
            "academic",
            "--fail-on",
            "warning",
            "--recursive",
            "--json",
        ])
        .arg(&*dir)
        .output()
        .unwrap();
    assert_eq!(out_cd_rec.status.code(), Some(2));
    let cd_rec: serde_json::Value = serde_json::from_slice(&out_cd_rec.stdout).unwrap();
    assert_eq!(cd_rec["total_files"], 2);
    assert_eq!(cd_rec["passed_files"], 1);
    assert_eq!(cd_rec["failed_files"], 1);
}

#[test]
fn cli_enforces_fail_fast_config_doctor_checks_and_staged_sync_frontmatter() {
    let dir = TempDirGuard::create_unique("fail_fast_cfg_sync");
    let bin = env!("CARGO_BIN_EXE_wordx");

    let home_dir = dir.join("home");
    #[cfg(windows)]
    let cfg_path = home_dir.join("wordx").join("config.toml");
    #[cfg(not(windows))]
    let cfg_path = home_dir.join(".config").join("wordx").join("config.toml");
    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();

    let set_home_env = |cmd: &mut Command| {
        #[cfg(windows)]
        cmd.env("APPDATA", &home_dir);
        #[cfg(not(windows))]
        cmd.env("HOME", &home_dir);
    };

    // Create sample manuscript for write-guard test
    let sample_doc = dir.join("manuscript.docx");
    create_new_docx(&sample_doc, &NewDocOptions::default()).unwrap();
    let mut pkg = DocxPackage::open(&sample_doc).unwrap();
    pkg.set_part_string(
        "word/document.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Original Draft Text</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        ),
    );
    pkg.save_atomic(&sample_doc, SaveOptions::default())
        .unwrap();
    let doc_before = fs::read(&sample_doc).unwrap();

    // 1. Malformed config.toml aborts write command before touching target .docx
    fs::write(&cfg_path, "author = \"unterminated\n").unwrap();
    let mut bad_cfg_cmd = Command::new(bin);
    set_home_env(&mut bad_cfg_cmd);
    let out_bad_cfg = bad_cfg_cmd
        .args([
            "edit",
            "replace-text",
            "--para",
            "p0",
            "--old",
            "Original",
            "--new",
            "Updated",
        ])
        .arg(&sample_doc)
        .output()
        .unwrap();
    assert_eq!(out_bad_cfg.status.code(), Some(1));
    let stderr_bad = String::from_utf8_lossy(&out_bad_cfg.stderr);
    assert!(stderr_bad.contains("config.toml"), "stderr: {stderr_bad}");
    assert!(stderr_bad.contains("line 1"), "stderr: {stderr_bad}");
    assert!(
        stderr_bad.contains("--ignore-config"),
        "stderr: {stderr_bad}"
    );
    assert_eq!(
        fs::read(&sample_doc).unwrap(),
        doc_before,
        "broken config.toml must leave target .docx untouched"
    );

    // 2. --ignore-config bypasses broken config.toml
    let mut bypass_cmd = Command::new(bin);
    set_home_env(&mut bypass_cmd);
    let out_bypass = bypass_cmd
        .args(["--ignore-config", "validate"])
        .arg(&sample_doc)
        .output()
        .unwrap();
    assert_eq!(out_bypass.status.code(), Some(0));

    // 3. wordx doctor runs even with broken config.toml and reports config_toml as error
    let mut doc_bad_cmd = Command::new(bin);
    set_home_env(&mut doc_bad_cmd);
    let out_doc_bad = doc_bad_cmd.args(["doctor", "--json"]).output().unwrap();
    assert_eq!(out_doc_bad.status.code(), Some(0));
    let doc_bad_json: serde_json::Value = serde_json::from_slice(&out_doc_bad.stdout).unwrap();
    let checks_bad = doc_bad_json["checks"].as_array().unwrap();
    assert_eq!(checks_bad[0]["name"], "config_toml");
    assert_eq!(checks_bad[0]["status"], "error");
    assert_eq!(checks_bad[0]["ok"], false);

    // 4. wordx doctor with valid custom zotero_db_path reports config_toml=ok and zotero_sqlite=ok
    let custom_zotero = dir.join("custom_zotero.sqlite");
    {
        let conn = rusqlite::Connection::open_with_flags(
            &custom_zotero,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_CREATE,
        )
        .unwrap();
        conn.execute_batch(
            "CREATE TABLE items (itemID INTEGER PRIMARY KEY, itemTypeID INT, key TEXT, libraryID INT, dateModified TEXT);",
        )
        .unwrap();
    }
    let escaped_zotero = custom_zotero.display().to_string().replace('\\', "\\\\");
    fs::write(
        &cfg_path,
        format!("author = \"Author\"\nzotero_db_path = \"{escaped_zotero}\"\n"),
    )
    .unwrap();
    let mut doc_good_cmd = Command::new(bin);
    set_home_env(&mut doc_good_cmd);
    let out_doc_good = doc_good_cmd.args(["doctor", "--json"]).output().unwrap();
    assert_eq!(out_doc_good.status.code(), Some(0));
    let doc_good_json: serde_json::Value = serde_json::from_slice(&out_doc_good.stdout).unwrap();
    let checks_good = doc_good_json["checks"].as_array().unwrap();
    assert_eq!(checks_good[0]["name"], "config_toml");
    assert_eq!(checks_good[0]["status"], "ok");
    let zotero_entry = checks_good
        .iter()
        .find(|c| c["name"] == "zotero_sqlite")
        .unwrap();
    assert_eq!(zotero_entry["status"], "ok");
    assert_eq!(zotero_entry["ok"], true);

    // 5. sync-frontmatter --check-only exits 2 on divergence & staged multi-target sync protects earlier targets
    let master_doc = dir.join("master.docx");
    let ch1_doc = dir.join("ch1.docx");
    let corrupt_doc = dir.join("ch2_corrupt.docx");
    let write_xml_doc = |path: &std::path::Path, xml: &str| {
        create_new_docx(path, &NewDocOptions::default()).unwrap();
        let mut p = DocxPackage::open(path).unwrap();
        p.set_part_string("word/document.xml", xml);
        p.save_atomic(path, SaveOptions::default()).unwrap();
    };
    write_xml_doc(
        &master_doc,
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Unified Manuscript Title</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Jane Doe</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Introduction</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        ),
    );
    write_xml_doc(
        &ch1_doc,
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Stale Chapter Title</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Chapter 1 body.</w:t></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        ),
    );
    fs::write(&corrupt_doc, b"corrupt-zip-data").unwrap();
    let ch1_before = fs::read(&ch1_doc).unwrap();

    // --check-only on diverged file outputs diff summary and exits 2
    let mut check_cmd = Command::new(bin);
    set_home_env(&mut check_cmd);
    let out_check = check_cmd
        .args(["sync-frontmatter", "--check-only"])
        .arg(&master_doc)
        .arg(&ch1_doc)
        .output()
        .unwrap();
    assert_eq!(out_check.status.code(), Some(2));
    let check_stdout = String::from_utf8_lossy(&out_check.stdout);
    assert!(
        check_stdout.contains("all_in_sync=false"),
        "stdout: {check_stdout}"
    );

    // Valid target + corrupt target fails and leaves ch1 byte-identical
    let mut staged_cmd = Command::new(bin);
    set_home_env(&mut staged_cmd);
    let out_staged = staged_cmd
        .args(["sync-frontmatter"])
        .arg(&master_doc)
        .arg(&ch1_doc)
        .arg(&corrupt_doc)
        .output()
        .unwrap();
    assert_eq!(out_staged.status.code(), Some(1));
    assert_eq!(
        fs::read(&ch1_doc).unwrap(),
        ch1_before,
        "first target must remain byte-identical when second target fails"
    );

    // --output-dir writes synced copy non-destructively
    let out_dir = dir.join("out_chapters");
    let mut outdir_cmd = Command::new(bin);
    set_home_env(&mut outdir_cmd);
    let out_dir_res = outdir_cmd
        .args(["sync-frontmatter", "--output-dir"])
        .arg(&out_dir)
        .arg(&master_doc)
        .arg(&ch1_doc)
        .output()
        .unwrap();
    assert_eq!(out_dir_res.status.code(), Some(0));
    assert_eq!(fs::read(&ch1_doc).unwrap(), ch1_before);
    assert!(out_dir.join("ch1.docx").is_file());
}
