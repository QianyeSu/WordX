use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

use wordx_pkg::{DocxPackage, NewDocOptions, SaveOptions, create_new_docx};

pub struct TempDirGuard(PathBuf);

impl TempDirGuard {
    pub fn create_unique(tag: &str) -> Self {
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
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl std::ops::Deref for TempDirGuard {
    type Target = Path;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<Path> for TempDirGuard {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    #[expect(
        clippy::disallowed_methods,
        reason = "test fixture directory cleanup on drop"
    )]
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg_attr(test, allow(dead_code))]
pub fn write_fixture_doc(path: &Path, body_xml: &str) {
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

#[cfg_attr(test, allow(dead_code))]
pub fn read_doc_xml(path: &Path) -> String {
    let pkg = DocxPackage::open(path).unwrap();
    pkg.read_part_string("word/document.xml").unwrap()
}

#[cfg_attr(test, allow(dead_code))]
pub fn parse_stderr_json_error(stderr: &[u8]) -> serde_json::Value {
    let text = String::from_utf8_lossy(stderr);
    serde_json::from_str(text.trim())
        .unwrap_or_else(|e| panic!("expected valid JSON error on stderr, got {text:?}: {e}"))
}

#[cfg_attr(test, allow(dead_code))]
pub fn run_wordx(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_wordx"))
        .args(args)
        .output()
        .expect("failed to execute wordx binary")
}

#[cfg_attr(test, allow(dead_code))]
pub fn run_wordx_ok(args: &[&str]) -> Output {
    let out = run_wordx(args);
    assert!(
        out.status.success(),
        "wordx {:?} failed (status={}):\nstdout:\n{}\nstderr:\n{}",
        args,
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    out
}

#[cfg_attr(test, allow(dead_code))]
pub fn run_wordx_json(args: &[&str]) -> Value {
    let out = run_wordx_ok(args);
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "invalid JSON from wordx {:?}: {e}\nstdout:\n{}",
            args,
            String::from_utf8_lossy(&out.stdout)
        )
    })
}
