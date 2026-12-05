use std::fs;
use std::path::PathBuf;
use std::process::Command;

use wordx_cite::validate_citations;
use wordx_omml::{
    MAX_OMML_DEPTH, MathFormatOptions, OmmlError, compile_latex_to_omml, extract_readable_math,
    lint_omml, normalize_omml_xml, try_extract_readable_math,
};
use wordx_pkg::{
    DocxPackage, NewDocOptions, PackageLimits, PkgError, SaveOptions, build_scaffold_bytes,
    create_new_docx, resolve_rel_target_checked,
};
use wordx_review::{LintProfile, lint_document};
use wordx_span::DocumentIndex;
use wordx_span::streaming::DocumentStats;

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

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Builds a minimal valid Stored ZIP archive with arbitrary raw entry names
/// (including unsafe traversal paths) without requiring extra test dependencies.
fn build_raw_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();

    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let name_len = name_bytes.len() as u16;
        let size = data.len() as u32;
        let crc = crc32(data);
        let lfh_offset = out.len() as u32;

        // Local file header (30 bytes + name)
        out.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method = Stored
        out.extend_from_slice(&0u32.to_le_bytes()); // mod time & date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory file header (46 bytes + name)
        cd.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
        cd.extend_from_slice(&20u16.to_le_bytes()); // version made by
        cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
        cd.extend_from_slice(&0u16.to_le_bytes()); // flags
        cd.extend_from_slice(&0u16.to_le_bytes()); // method = Stored
        cd.extend_from_slice(&0u32.to_le_bytes()); // mod time & date
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&size.to_le_bytes());
        cd.extend_from_slice(&size.to_le_bytes());
        cd.extend_from_slice(&name_len.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // extra len
        cd.extend_from_slice(&0u16.to_le_bytes()); // comment len
        cd.extend_from_slice(&0u16.to_le_bytes()); // disk number start
        cd.extend_from_slice(&0u16.to_le_bytes()); // internal file attrs
        cd.extend_from_slice(&0u32.to_le_bytes()); // external file attrs
        cd.extend_from_slice(&lfh_offset.to_le_bytes());
        cd.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);

    // End of central directory record (22 bytes)
    let count = entries.len() as u16;
    out.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
    out.extend_from_slice(&0u16.to_le_bytes()); // disk
    out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
}

#[test]
fn rejects_zip_bomb_ratios_and_size_limits() {
    let base = build_scaffold_bytes(&NewDocOptions::default()).unwrap();
    let mut pkg = DocxPackage::from_bytes(base).unwrap();
    // 2 MiB of zeros compresses > 500:1 when stored as Deflated (.bin is not precompressed).
    pkg.set_part_bytes("word/bomb.bin", vec![0u8; 2 * 1024 * 1024]);
    let (bomb_bytes, _, _) = pkg.save_to_bytes().unwrap();

    let err_default = DocxPackage::from_bytes(bomb_bytes.clone()).unwrap_err();
    assert!(
        matches!(err_default, PkgError::ZipBombLimitExceeded(_)),
        "expected ZipBombLimitExceeded, got {err_default:?}"
    );

    let err_part = DocxPackage::from_bytes_with_limits(
        bomb_bytes.clone(),
        PackageLimits {
            max_part_bytes: 512,
            ..PackageLimits::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err_part, PkgError::ZipBombLimitExceeded(_)));

    let err_entries = DocxPackage::from_bytes_with_limits(
        bomb_bytes.clone(),
        PackageLimits {
            max_entries: 2,
            ..PackageLimits::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err_entries, PkgError::ZipBombLimitExceeded(_)));

    let dir = temp_test_dir("zip_bomb_cli");
    let bomb_path = dir.join("bomb.docx");
    fs::write(&bomb_path, &bomb_bytes).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wordx"))
        .args(["validate", "--json"])
        .arg(&bomb_path)
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "CLI validate must fail cleanly on ZIP bomb"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_zip_slip_traversal_and_unsafe_paths() {
    let ok_zip = build_raw_stored_zip(&[("word/document.xml", b"<w:document/>")]);
    assert!(DocxPackage::from_bytes(ok_zip).is_ok());

    for bad_entry in [
        "../../etc/passwd",
        "word/../../../secret.xml",
        r"C:\evil.xml",
        "word/\x01bad.xml",
        "word/./dot.xml",
    ] {
        let evil_zip = build_raw_stored_zip(&[(bad_entry, b"pwn")]);
        let err = DocxPackage::from_bytes(evil_zip).unwrap_err();
        assert!(
            matches!(err, PkgError::InvalidPartName(_)),
            "expected InvalidPartName for '{bad_entry}', got {err:?}"
        );
    }

    for rel_escape in ["../../../etc/shadow", "../../escape.xml", r"..\..\evil.xml"] {
        let err =
            resolve_rel_target_checked("word/_rels/document.xml.rels", rel_escape).unwrap_err();
        assert!(matches!(err, PkgError::InvalidPartName(_)));
    }
    assert!(matches!(
        resolve_rel_target_checked("_rels/.rels", "../escape.xml"),
        Err(PkgError::InvalidPartName(_))
    ));
}

#[test]
fn rejects_truncated_eocd_and_corrupt_zip_headers() {
    let valid = build_scaffold_bytes(&NewDocOptions::default()).unwrap();
    assert!(valid.len() > 64);

    let truncated_eocd = valid[..valid.len() - 10].to_vec();
    assert!(matches!(
        DocxPackage::from_bytes(truncated_eocd),
        Err(PkgError::Zip(_))
    ));

    let half = valid[..valid.len() / 2].to_vec();
    assert!(matches!(
        DocxPackage::from_bytes(half),
        Err(PkgError::Zip(_))
    ));

    for garbage in [
        vec![],
        b"PK\x03\x04truncated".to_vec(),
        b"not-a-zip".to_vec(),
    ] {
        assert!(matches!(
            DocxPackage::from_bytes(garbage),
            Err(PkgError::Zip(_))
        ));
    }
}

#[test]
fn detects_unbalanced_word_fields_without_panic() {
    let doc_xml = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationItems":[]} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(Smith, 2024)</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc_xml).unwrap();
    assert!(!idx.orphan_fld_chars.is_empty());
    assert!(idx.fields.iter().any(|f| !f.balanced));

    let cite_rep = validate_citations(doc_xml, &idx);
    assert!(!cite_rep.is_ok());

    let lint_issues = lint_document(doc_xml, &idx, LintProfile::Academic);
    assert!(lint_issues.iter().any(|i| i.code == "W002"));

    let dir = temp_test_dir("unbalanced_fields");
    let path = dir.join("unbalanced.docx");
    create_new_docx(&path, &NewDocOptions::default()).unwrap();
    let mut pkg = DocxPackage::open(&path).unwrap();
    pkg.set_part_string("word/document.xml", doc_xml);
    pkg.save_atomic(
        &path,
        SaveOptions {
            session_backup: false,
            strip_quarantine: false,
            expected_sha256: None,
        },
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_wordx"))
        .args(["validate", "--json"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(val["ok"], false);
    assert!(
        !val["citation_report"]["errors"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn skips_deeply_nested_mc_fallback_without_leakage_or_corruption() {
    let doc_xml = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
        r#"<w:p><mc:AlternateContent><mc:Choice Requires="wps"><w:r><w:t>VISIBLE_CHOICE</w:t></w:r></mc:Choice><mc:Fallback><mc:AlternateContent><mc:Choice Requires="wps"><w:r><w:t>INNER_FALLBACK_CHOICE</w:t></w:r></mc:Choice><mc:Fallback><w:p><w:r><w:t>DEEP_FALLBACK_TRAP</w:t></w:r><m:oMath><m:r><w:rPr><w:rFonts w:ascii="Arial"/></w:rPr><m:t>a-b/c</m:t></m:r></m:oMath></w:p></mc:Fallback></mc:AlternateContent></mc:Fallback></mc:AlternateContent></w:p>"#,
        r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
    );

    let idx = DocumentIndex::parse(doc_xml).unwrap();
    assert_eq!(idx.paragraphs.len(), 1);
    assert!(idx.paragraphs[0].final_text.contains("VISIBLE_CHOICE"));
    assert!(
        !idx.paragraphs[0]
            .final_text
            .contains("INNER_FALLBACK_CHOICE")
    );
    assert!(!idx.paragraphs[0].final_text.contains("DEEP_FALLBACK_TRAP"));
    assert!(idx.math_spans.is_empty());

    let stats = DocumentStats::scan_streaming(doc_xml.as_bytes()).unwrap();
    assert_eq!(stats.paragraphs, 1);
    assert_eq!(stats.math_blocks, 0);

    let issues = lint_document(doc_xml, &idx, LintProfile::Nature);
    assert!(!issues.iter().any(|i| i.code.starts_with("OMML")));
    assert!(lint_omml(doc_xml).is_empty());

    let (norm, rep) = normalize_omml_xml(
        doc_xml,
        &MathFormatOptions {
            font: "Cambria Math".to_string(),
            fix_minus: true,
            normalize_sty: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rep.total_patches, 0);
    assert_eq!(norm, doc_xml);
}

#[test]
fn flags_invalid_and_non_hex_para_id_via_validate_cli() {
    let doc_xml = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body>"#,
        r#"<w:p w14:paraId="00000000"><w:r><w:t>Zero paraId</w:t></w:r></w:p>"#,
        r#"<w:p w14:paraId="A0000001"><w:r><w:t>Out of range paraId</w:t></w:r></w:p>"#,
        r#"<w:p w14:paraId="ZZZZ1234"><w:r><w:t>Non-hex paraId</w:t></w:r></w:p>"#,
        r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
    );
    let idx = DocumentIndex::parse(doc_xml).unwrap();
    assert_eq!(idx.paragraphs.len(), 3);

    let dir = temp_test_dir("invalid_paraid");
    let path = dir.join("paraid.docx");
    create_new_docx(&path, &NewDocOptions::default()).unwrap();
    let mut pkg = DocxPackage::open(&path).unwrap();
    pkg.set_part_string("word/document.xml", doc_xml);
    pkg.save_atomic(
        &path,
        SaveOptions {
            session_backup: false,
            strip_quarantine: false,
            expected_sha256: None,
        },
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_wordx"))
        .args(["validate", "--json"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(val["ok"], false);
    let errs = serde_json::to_string(&val["part_errors"]).unwrap();
    assert!(errs.contains("00000000"), "errs: {errs}");
    assert!(errs.contains("A0000001"), "errs: {errs}");
    assert!(errs.contains("ZZZZ1234"), "errs: {errs}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn flags_malformed_zotero_csl_json_gracefully() {
    let doc_xml = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        r#"<w:p>"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"broken" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(Bad1)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationItems":"not-an-array"} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(Bad2)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        r#"</w:p>"#,
        r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
    );

    let idx = DocumentIndex::parse(doc_xml).unwrap();
    let rep = validate_citations(doc_xml, &idx);
    assert!(!rep.is_ok());
    assert_eq!(rep.errors.len(), 2);

    let lint_issues = lint_document(doc_xml, &idx, LintProfile::Academic);
    assert_eq!(lint_issues.iter().filter(|i| i.code == "W002").count(), 2);

    let dir = temp_test_dir("malformed_zotero");
    let path = dir.join("zotero_bad.docx");
    create_new_docx(&path, &NewDocOptions::default()).unwrap();
    let mut pkg = DocxPackage::open(&path).unwrap();
    pkg.set_part_string("word/document.xml", doc_xml);
    pkg.save_atomic(
        &path,
        SaveOptions {
            session_backup: false,
            strip_quarantine: false,
            expected_sha256: None,
        },
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_wordx"))
        .args(["validate", "--json"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(val["ok"], false);
    assert_eq!(
        val["citation_report"]["errors"].as_array().unwrap().len(),
        2
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_deeply_nested_latex_and_omml_beyond_max_depth() {
    let mut deep_frac = String::from("x");
    for _ in 0..=MAX_OMML_DEPTH + 10 {
        deep_frac = format!(r"\frac{{{deep_frac}}}{{1}}");
    }
    assert!(matches!(
        compile_latex_to_omml(&deep_frac, false),
        Err(OmmlError::NestingLimitExceeded)
    ));

    let mut deep_braces = String::from("x");
    for _ in 0..=MAX_OMML_DEPTH + 10 {
        deep_braces = format!("{{{deep_braces}}}");
    }
    assert!(matches!(
        compile_latex_to_omml(&deep_braces, false),
        Err(OmmlError::NestingLimitExceeded)
    ));

    let mut deep_sqrt = String::from("x");
    for _ in 0..=MAX_OMML_DEPTH + 10 {
        deep_sqrt = format!(r"\sqrt{{{deep_sqrt}}}");
    }
    assert!(matches!(
        compile_latex_to_omml(&deep_sqrt, false),
        Err(OmmlError::NestingLimitExceeded)
    ));

    let mut deep_omml = String::from("<m:oMath>");
    for _ in 0..=MAX_OMML_DEPTH + 10 {
        deep_omml.push_str("<m:f><m:num>");
    }
    deep_omml.push_str("<m:r><m:t>x</m:t></m:r>");
    for _ in 0..=MAX_OMML_DEPTH + 10 {
        deep_omml.push_str("</m:num><m:den><m:r><m:t>1</m:t></m:r></m:den></m:f>");
    }
    deep_omml.push_str("</m:oMath>");

    assert!(matches!(
        try_extract_readable_math(&deep_omml),
        Err(OmmlError::NestingLimitExceeded)
    ));
    assert_eq!(extract_readable_math(&deep_omml), "");

    let out = Command::new(env!("CARGO_BIN_EXE_wordx"))
        .args(["math", "render", &deep_frac])
        .output()
        .unwrap();
    assert!(!out.status.success());
}
