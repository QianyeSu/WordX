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

fn render_math(bin: &str, latex: &str, display: bool) -> String {
    let mut args = vec!["math", "render", latex];
    if display {
        args.push("--display");
    }
    let out = Command::new(bin).args(&args).output().unwrap();
    assert!(
        out.status.success(),
        "math render failed for {latex}: stderr={}",
        std::str::from_utf8(&out.stderr).unwrap_or("<non-utf8>")
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
fn cli_math_render_and_read_roundtrip_extended_omml_constructs() {
    let bin = env!("CARGO_BIN_EXE_wordx");
    let dir = temp_test_dir("omml_roundtrip");
    let docx_path = dir.join("math_roundtrip.docx");
    create_new_docx(&docx_path, &NewDocOptions::default()).unwrap();

    let braket_xml = render_math(bin, r"\left\langle \psi \middle| \phi \right\rangle", false);
    assert!(braket_xml.contains(r#"<m:sepChr m:val="|"/>"#));
    assert!(braket_xml.contains(r#"<m:begChr m:val="⟨"/>"#));

    let boxed_xml = render_math(bin, r"\boxed{E = mc^2}", true);
    assert!(boxed_xml.contains("<m:borderBox>"));

    let spre_xml = render_math(bin, r"\prescript{238}{92}{U}", false);
    assert!(spre_xml.contains("<m:sPre>"));

    let substack_xml = render_math(bin, r"\sum_{\substack{i=1 \\ i\neq j}}^{n} a_{ij}", false);
    assert!(substack_xml.contains(r#"<m:type m:val="noBar"/>"#));

    let scr_xml = render_math(bin, r"\mathsf{T} + \mathfrak{g} + \mathtt{id}", false);
    assert!(scr_xml.contains(r#"<m:scr m:val="sans-serif"/>"#));
    assert!(scr_xml.contains(r#"<m:scr m:val="fraktur"/>"#));
    assert!(scr_xml.contains(r#"<m:scr m:val="monospace"/>"#));

    let func_xml = concat!(
        r#"<m:oMath><m:func><m:funcPr><m:ctrlPr/></m:funcPr>"#,
        r#"<m:fName><m:r><m:t>sin</m:t></m:r></m:fName>"#,
        r#"<m:e><m:r><m:t>x</m:t></m:r></m:e></m:func></m:oMath>"#,
    );

    let mut pkg = DocxPackage::open(&docx_path).unwrap();
    pkg.set_part_string(
        "word/document.xml",
        &format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p>{}</w:p>"#,
                r#"<w:p>{}</w:p>"#,
                r#"<w:p>{}</w:p>"#,
                r#"<w:p>{}</w:p>"#,
                r#"<w:p>{}</w:p>"#,
                r#"<w:p>{}</w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
            braket_xml, boxed_xml, spre_xml, substack_xml, scr_xml, func_xml
        ),
    );
    pkg.save_atomic(
        &docx_path,
        SaveOptions {
            session_backup: false,
            strip_quarantine: false,
            expected_sha256: None,
        },
    )
    .unwrap();

    let val_out = Command::new(bin)
        .args(["validate", "--json"])
        .arg(&docx_path)
        .output()
        .unwrap();
    assert_eq!(
        val_out.status.code(),
        Some(0),
        "validate failed: {}",
        std::str::from_utf8(&val_out.stdout).unwrap_or("<non-utf8>")
    );

    let read_out = Command::new(bin)
        .args(["read"])
        .arg(&docx_path)
        .output()
        .unwrap();
    assert_eq!(read_out.status.code(), Some(0));
    let md = String::from_utf8(read_out.stdout).unwrap();
    assert!(md.contains(r"\left⟨ψ|φ\right⟩"), "missing braket in: {md}");
    assert!(md.contains(r"\boxed{E=mc^2}"), "missing boxed in: {md}");
    assert!(
        md.contains(r"\prescript{238}{92}{U}"),
        "missing sPre in: {md}"
    );
    assert!(
        md.contains(r"\substack{i=1 \\ i≠j}"),
        "missing substack in: {md}"
    );
    assert!(
        md.contains(r"\mathsf{T}+\mathfrak{g}+\mathtt{id}"),
        "missing script styles in: {md}"
    );
    assert!(md.contains(r"\sin x"), "missing m:func in: {md}");

    let _ = fs::remove_dir_all(&dir);
}
