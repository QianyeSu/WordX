use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;
use wordx_pkg::{DocxPackage, NewDocOptions, SaveOptions, create_new_docx};
use wordx_span::DocumentIndex;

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
fn cli_review_multipart_and_deleted_para_break_and_clean_comments() {
    let dir = temp_test_dir("review_multipart");
    let src = dir.join("multi.docx");
    let accepted = dir.join("accepted.docx");
    let rejected = dir.join("rejected.docx");
    let cleaned = dir.join("cleaned.docx");

    create_new_docx(&src, &NewDocOptions::default()).unwrap();

    let mut pkg = DocxPackage::open(&src).unwrap();
    pkg.set_part_string(
        "word/document.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:rPr><w:del w:id="1" w:author="Alice" w:date="2026-01-01T00:00:00Z"/></w:rPr></w:pPr>"#,
            r#"<w:commentRangeStart w:id="0"/><w:commentRangeStart w:id="1"/>"#,
            r#"<w:r><w:t xml:space="preserve">First </w:t><w:commentReference w:id="0"/><w:commentReference w:id="1"/></w:r>"#,
            r#"<w:commentRangeEnd w:id="0"/><w:commentRangeEnd w:id="1"/></w:p>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr><w:r><w:t xml:space="preserve">Second </w:t></w:r>"#,
            r#"<w:ins w:id="2" w:author="Bob" w:date="2026-01-02T00:00:00Z"><w:r><w:t>extra</w:t></w:r></w:ins></w:p>"#,
            r#"</w:body></w:document>"#,
        ),
    );
    pkg.set_part_string(
        "word/footnotes.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:footnote w:id="1"><w:p><w:del w:id="3" w:author="Bob" w:date="2026-01-02T00:00:00Z"><w:r><w:delText>Old footnote</w:delText></w:r></w:del></w:p></w:footnote>"#,
            r#"</w:footnotes>"#,
        ),
    );
    pkg.set_part_string(
        "word/endnotes.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:endnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:endnote w:id="1"><w:p><w:ins w:id="4" w:author="Alice" w:date="2026-01-02T00:00:00Z"><w:r><w:t>New endnote</w:t></w:r></w:ins></w:p></w:endnote>"#,
            r#"</w:endnotes>"#,
        ),
    );
    pkg.set_part_string(
        "word/header1.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:p><w:ins w:id="5" w:author="Alice" w:date="2026-01-03T00:00:00Z"><w:r><w:t>New header</w:t></w:r></w:ins></w:p>"#,
            r#"</w:hdr>"#,
        ),
    );
    pkg.set_part_string(
        "word/footer1.xml",
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:p><w:del w:id="6" w:author="Bob" w:date="2026-01-03T00:00:00Z"><w:r><w:delText>Old footer</w:delText></w:r></w:del></w:p>"#,
            r#"</w:ftr>"#,
        ),
    );
    pkg.save_atomic(
        &src,
        SaveOptions {
            session_backup: false,
            strip_quarantine: false,
            expected_sha256: None,
        },
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_wordx");

    // 1. review list --json discovers revisions across all 5 parts.
    let list_out = Command::new(bin)
        .args(["review", "list", "--json"])
        .arg(&src)
        .output()
        .unwrap();
    assert_eq!(
        list_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&list_out.stderr)
    );
    let listed: Vec<Value> = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(listed.len(), 6, "{listed:?}");
    let parts_seen: Vec<&str> = listed
        .iter()
        .filter_map(|v| v.get("part").and_then(Value::as_str))
        .collect();
    for expected in [
        "word/document.xml",
        "word/footnotes.xml",
        "word/endnotes.xml",
        "word/header1.xml",
        "word/footer1.xml",
    ] {
        assert!(
            parts_seen.contains(&expected),
            "missing {expected} in {parts_seen:?}"
        );
    }

    // 2. review summary --format json aggregates across all 5 parts.
    let sum_out = Command::new(bin)
        .args(["review", "summary", "--format", "json"])
        .arg(&src)
        .output()
        .unwrap();
    assert_eq!(sum_out.status.code(), Some(0));
    let summary: Value = serde_json::from_slice(&sum_out.stdout).unwrap();
    assert_eq!(summary["total_revisions"], 6);
    assert_eq!(summary["parts_scanned"].as_array().unwrap().len(), 5);

    // 3. review accept --author Alice merges deleted paragraph break + accepts endnotes/header1 only.
    fs::copy(&src, &accepted).unwrap();
    let acc_out = Command::new(bin)
        .args(["review", "accept", "--author", "Alice", "--json"])
        .arg(&accepted)
        .output()
        .unwrap();
    assert_eq!(
        acc_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&acc_out.stderr)
    );
    let acc_json: Value = serde_json::from_slice(&acc_out.stdout).unwrap();
    assert_eq!(acc_json["para_breaks_merged"], 1);
    assert_eq!(acc_json["ins_unwrapped"], 2);
    let acc_pkg = DocxPackage::open(&accepted).unwrap();
    let acc_doc = acc_pkg.read_part_string("word/document.xml").unwrap();
    assert_eq!(DocumentIndex::parse(&acc_doc).unwrap().paragraphs.len(), 1);
    assert!(acc_doc.contains("<w:sectPr><w:pgSz"));
    assert!(
        !acc_pkg
            .read_part_string("word/header1.xml")
            .unwrap()
            .contains("<w:ins")
    );
    assert!(
        !acc_pkg
            .read_part_string("word/endnotes.xml")
            .unwrap()
            .contains("<w:ins")
    );
    // Bob's footnote revision remains untouched.
    assert!(
        acc_pkg
            .read_part_string("word/footnotes.xml")
            .unwrap()
            .contains("<w:del")
    );

    // 4. review reject --all strips deleted paragraph break WITHOUT merging + rejects all 5 parts.
    fs::copy(&src, &rejected).unwrap();
    let rej_out = Command::new(bin)
        .args(["review", "reject", "--all", "--json"])
        .arg(&rejected)
        .output()
        .unwrap();
    assert_eq!(
        rej_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&rej_out.stderr)
    );
    let rej_pkg = DocxPackage::open(&rejected).unwrap();
    let rej_doc = rej_pkg.read_part_string("word/document.xml").unwrap();
    assert_eq!(DocumentIndex::parse(&rej_doc).unwrap().paragraphs.len(), 2);
    assert!(!rej_doc.contains("<w:del"));
    assert!(!rej_doc.contains("<w:ins"));
    assert!(
        rej_pkg
            .read_part_string("word/footnotes.xml")
            .unwrap()
            .contains("Old footnote")
    );
    assert!(
        !rej_pkg
            .read_part_string("word/endnotes.xml")
            .unwrap()
            .contains("New endnote")
    );

    // 5. export-clean strips BOTH commentReference tags from mixed run while keeping run text.
    let exp_out = Command::new(bin)
        .args(["review", "export-clean"])
        .arg(&src)
        .arg("-o")
        .arg(&cleaned)
        .output()
        .unwrap();
    assert_eq!(
        exp_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&exp_out.stderr)
    );
    let clean_pkg = DocxPackage::open(&cleaned).unwrap();
    let clean_doc = clean_pkg.read_part_string("word/document.xml").unwrap();
    assert!(!clean_doc.contains("commentReference"));
    assert!(!clean_doc.contains("commentRange"));
    assert!(clean_doc.contains("First "));

    let _ = fs::remove_dir_all(&dir);
}
