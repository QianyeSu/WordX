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
fn cli_edit_preserves_symbol_hyphen_hyperlink_move_from_and_dedups_zip() {
    let dir = temp_test_dir("issue_192");
    let doc = dir.join("cluster_guard.docx");
    let dup_doc = dir.join("dup_zip.docx");
    let bin = env!("CARGO_BIN_EXE_wordx");

    create_new_docx(&doc, &NewDocOptions::default()).unwrap();
    let mut pkg = DocxPackage::open(&doc).unwrap();
    pkg.set_part_string(
        "word/document.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Alpha </w:t></w:r><w:r><w:t>x</w:t><w:noBreakHyphen/><w:t>y</w:t></w:r><w:r><w:sym w:font="Symbol" w:char="F061"/></w:r><w:r><w:t xml:space="preserve"> beta</w:t></w:r></w:p>"#,
            r#"<w:p><w:hyperlink><w:r><w:t>link</w:t></w:r></w:hyperlink><w:r><w:t xml:space="preserve"> target</w:t></w:r></w:p>"#,
            r#"<w:p><w:moveFrom w:id="9" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>target</w:t></w:r></w:moveFrom><w:r><w:t xml:space="preserve"> live target</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
        ),
    );
    pkg.save_atomic(
        &doc,
        SaveOptions {
            session_backup: false,
            strip_quarantine: false,
            expected_sha256: None,
        },
    )
    .unwrap();

    // 1. Replace text after <w:sym/> and <w:noBreakHyphen/> -> glyphs stay intact.
    let out1 = Command::new(bin)
        .args(["edit", "replace-text"])
        .arg(&doc)
        .args(["--para", "p0", "--old", "beta", "--new", "gamma"])
        .output()
        .unwrap();
    assert!(
        out1.status.success(),
        "p0 replace failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );

    // 2. Replace text inside hyperlink -> outer run remains isolated from hyperlink.
    let out2 = Command::new(bin)
        .args(["edit", "replace-text"])
        .arg(&doc)
        .args(["--para", "p1", "--old", "link", "--new", "url"])
        .output()
        .unwrap();
    assert!(
        out2.status.success(),
        "p1 replace failed: {}",
        String::from_utf8_lossy(&out2.stderr)
    );

    // 3. Replace text in paragraph containing <w:moveFrom> -> only live text changes.
    let out3 = Command::new(bin)
        .args(["edit", "replace-text"])
        .arg(&doc)
        .args([
            "--para", "p2", "--old", "target", "--new", "updated", "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out3.status.success(),
        "p2 replace failed: {}",
        String::from_utf8_lossy(&out3.stderr)
    );
    let rep3: serde_json::Value = serde_json::from_slice(&out3.stdout).unwrap();
    assert_eq!(rep3["replacements"], 1);

    let after_pkg = DocxPackage::open(&doc).unwrap();
    let after_xml = after_pkg.read_part_string("word/document.xml").unwrap();
    assert!(after_xml.contains("<w:noBreakHyphen/>"));
    assert!(after_xml.contains(r#"<w:sym w:font="Symbol" w:char="F061"/>"#));
    assert!(after_xml.contains("gamma"));
    assert!(
        after_xml.contains("<w:hyperlink>")
            && after_xml.contains("<w:t>url</w:t></w:r></w:hyperlink>")
            && after_xml
                .contains(r#"</w:hyperlink><w:r><w:t xml:space="preserve"> target</w:t></w:r>"#)
    );
    assert!(after_xml.contains(
        r#"<w:moveFrom w:id="9" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>target</w:t></w:r></w:moveFrom>"#
    ));
    assert!(
        after_xml.contains("> live </w:t></w:r>")
            && after_xml.contains("<w:t>updated</w:t></w:r></w:p>")
            && !after_xml.contains("live target")
    );

    // 4. Duplicate ZIP entries are deduplicated cleanly upon CLI save.
    create_new_docx(&dup_doc, &NewDocOptions::default()).unwrap();
    let mut dup_pkg = DocxPackage::open(&dup_doc).unwrap();
    dup_pkg.set_part_string(
        "word/document.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Hello</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
        ),
    );
    dup_pkg.set_part_bytes("word/media/dup.png", b"img1".to_vec());
    dup_pkg.set_part_bytes("word/media/duq.png", b"img2".to_vec());
    dup_pkg
        .save_atomic(
            &dup_doc,
            SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

    let mut raw_zip = fs::read(&dup_doc).unwrap();
    let needle = b"word/media/duq.png";
    let repl = b"word/media/dup.png";
    for i in 0..=raw_zip.len() - needle.len() {
        if &raw_zip[i..i + needle.len()] == needle {
            raw_zip[i..i + needle.len()].copy_from_slice(repl);
        }
    }
    fs::write(&dup_doc, &raw_zip).unwrap();
    assert!(
        !DocxPackage::open(&dup_doc)
            .unwrap()
            .duplicate_zip_entries()
            .is_empty()
    );

    let out_dedup = Command::new(bin)
        .args(["edit", "replace-text"])
        .arg(&dup_doc)
        .args(["--para", "p0", "--old", "Hello", "--new", "World"])
        .output()
        .unwrap();
    assert!(
        out_dedup.status.success(),
        "dedup save failed: {}",
        String::from_utf8_lossy(&out_dedup.stderr)
    );
    let saved_dup_pkg = DocxPackage::open(&dup_doc).unwrap();
    assert!(saved_dup_pkg.duplicate_zip_entries().is_empty());

    let out_val = Command::new(bin)
        .args(["validate", "--json"])
        .arg(&doc)
        .output()
        .unwrap();
    assert_eq!(out_val.status.code(), Some(0));

    let _ = fs::remove_dir_all(&dir);
}
