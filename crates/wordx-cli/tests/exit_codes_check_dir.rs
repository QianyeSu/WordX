use std::fs;
use std::path::PathBuf;
use std::process::Command;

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

#[test]
fn cli_returns_semantic_exit_codes_0_1_2_3_and_check_dir_scans_bounded() {
    let dir = temp_test_dir("exit_codes");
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

    // Exit code 1: runtime/I-O error (missing file) & usage error (unknown flag)
    let out_missing = Command::new(bin)
        .args(["validate"])
        .arg(dir.join("does_not_exist.docx"))
        .output()
        .unwrap();
    assert_eq!(out_missing.status.code(), Some(1));

    let out_usage = Command::new(bin)
        .args(["--definitely-not-a-flag"])
        .output()
        .unwrap();
    assert_eq!(out_usage.status.code(), Some(1));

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
    strict_pkg.set_part_bytes("word/media/unused.png", vec![0x89, 0x50, 0x4E, 0x47]);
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
        .arg(dir.path())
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
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(out_cd_rec.status.code(), Some(2));
    let cd_rec: serde_json::Value = serde_json::from_slice(&out_cd_rec.stdout).unwrap();
    assert_eq!(cd_rec["total_files"], 2);
    assert_eq!(cd_rec["passed_files"], 1);
    assert_eq!(cd_rec["failed_files"], 1);

    let _ = fs::remove_dir_all(&dir);
}
