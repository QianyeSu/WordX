use std::fs;
use std::io::{BufRead, BufReader, Write};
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

fn build_large_synthetic_docx(path: &Path, para_count: usize) {
    create_new_docx(path, &NewDocOptions::default()).unwrap();
    let mut xml = String::with_capacity(para_count * 180 + 512);
    xml.push_str(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
    );
    for i in 0..para_count {
        xml.push_str(&format!(
            r#"<w:p><w:r><w:t>Global Circulation (GC) synthetic sample paragraph {i:04} covering 1990-2020 citing Smith, A. et al. with p &lt; 0.05.</w:t></w:r></w:p>"#,
        ));
    }
    xml.push_str(r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#);

    let mut pkg = DocxPackage::open(path).unwrap();
    pkg.set_part_string("word/document.xml", &xml);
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

/// Spawns `wordx` with `args`, reads up to `lines_to_read` lines from stdout,
/// drops the stdout pipe early to trigger `BrokenPipe` in the child, and asserts
/// clean exit code `0` with completely empty stderr (even under `RUST_BACKTRACE=1`).
fn assert_early_pipe_close_exits_zero(args: &[&str], lines_to_read: usize) -> String {
    let bin = env!("CARGO_BIN_EXE_wordx");
    let mut child = Command::new(bin)
        .args(args)
        .env("RUST_BACKTRACE", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn wordx {args:?}: {e}"));

    let mut captured = String::new();
    {
        let stdout = child.stdout.take().expect("piped stdout");
        if lines_to_read > 0 {
            let mut reader = BufReader::new(stdout);
            for _ in 0..lines_to_read {
                let mut line = String::new();
                let n = reader.read_line(&mut line).unwrap();
                if n == 0 {
                    break;
                }
                captured.push_str(&line);
            }
            // Dropping `reader` drops `stdout` and closes the read end of the pipe.
        }
        // When `lines_to_read == 0`, `stdout` is dropped immediately.
    }

    let output = child
        .wait_with_output()
        .unwrap_or_else(|e| panic!("failed waiting on wordx {args:?}: {e}"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "expected exit code 0 on early pipe close for `wordx {}`, got status={:?}, stderr={stderr:?}",
        args.join(" "),
        output.status,
    );
    assert!(
        stderr.is_empty(),
        "expected empty stderr (no panic/backtrace) on early pipe close for `wordx {}`, got: {stderr:?}",
        args.join(" "),
    );
    captured
}

#[test]
fn piped_cli_commands_exit_zero_without_panic_on_stdout_broken_pipe() {
    let dir = temp_test_dir("broken_pipe_stdout");
    let large_doc = dir.join("synthetic_large.docx");
    let small_warn_doc = dir.join("synthetic_small_warn.docx");
    // 2500 paragraphs yields >250 KiB for read/search/export and >1 MiB for lint --json,
    // comfortably exceeding Unix (64 KiB) and Windows (4 KiB) OS pipe buffers.
    build_large_synthetic_docx(&large_doc, 2500);
    build_large_synthetic_docx(&small_warn_doc, 2);
    let large_path = large_doc.to_str().unwrap();

    // 1. `wordx lint <doc> --profile nature --json | head -n 5`
    let lint_json_head = assert_early_pipe_close_exits_zero(
        &["lint", large_path, "--profile", "nature", "--json"],
        5,
    );
    assert!(
        lint_json_head.trim_start().starts_with('{'),
        "expected JSON object prefix, got: {lint_json_head:?}"
    );

    // 2. `wordx lint <doc> --profile nature | head -n 5`
    let lint_text_head =
        assert_early_pipe_close_exits_zero(&["lint", large_path, "--profile", "nature"], 5);
    assert!(
        lint_text_head.contains("lint issue"),
        "expected lint header line, got: {lint_text_head:?}"
    );

    // 3. `wordx read <doc> | head -n 5`
    let read_head = assert_early_pipe_close_exits_zero(&["read", large_path], 5);
    assert!(
        read_head.contains("[p0]"),
        "expected paragraph prefix [p0], got: {read_head:?}"
    );

    // 4. `wordx read <doc> --format json | head -n 5`
    let read_json_head =
        assert_early_pipe_close_exits_zero(&["read", large_path, "--format", "json"], 5);
    assert!(
        read_json_head.trim_start().starts_with('['),
        "expected JSON array prefix, got: {read_json_head:?}"
    );

    // 5. `wordx completions bash | head -n 5` and immediate-close variant
    let comp_head = assert_early_pipe_close_exits_zero(&["completions", "bash"], 5);
    assert!(
        !comp_head.trim().is_empty(),
        "expected non-empty bash completion prefix"
    );
    let _ = assert_early_pipe_close_exits_zero(&["completions", "bash"], 0);

    // 6. `wordx export md <doc> | head -n 5`
    let md_head = assert_early_pipe_close_exits_zero(&["export", "md", large_path], 5);
    assert!(
        md_head.contains("Global Circulation"),
        "expected exported markdown prefix, got: {md_head:?}"
    );

    // 7. `wordx search <doc> Global | head -n 5` (exercises raw `println!` loop + BrokenPipe panic hook)
    let search_head = assert_early_pipe_close_exits_zero(&["search", large_path, "Global"], 5);
    assert!(
        search_head.contains("matching paragraph"),
        "expected search summary header, got: {search_head:?}"
    );

    // 8. Real error exit codes must remain completely unchanged.
    let bin = env!("CARGO_BIN_EXE_wordx");
    let missing = Command::new(bin)
        .args(["validate"])
        .arg(dir.join("does_not_exist.docx"))
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("error:"),
        "expected error message on missing file"
    );

    let lint_fail = Command::new(bin)
        .args(["lint", "--profile", "academic", "--fail-on", "warning"])
        .arg(&small_warn_doc)
        .output()
        .unwrap();
    assert_eq!(lint_fail.status.code(), Some(2));

    // 9. `wordx mcp` stdio JSON-RPC framing & exact 50 tools remain intact.
    let mut mcp_child = Command::new(bin)
        .args(["mcp", "--allow-dir"])
        .arg(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = mcp_child.stdin.as_mut().unwrap();
        let reqs = [
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2024-11-05" }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list",
                "params": {}
            }),
        ];
        for req in reqs {
            writeln!(stdin, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        }
    }
    let mcp_out = mcp_child.wait_with_output().unwrap();
    assert!(
        mcp_out.status.success(),
        "wordx mcp failed: stderr={}",
        String::from_utf8_lossy(&mcp_out.stderr)
    );
    let responses: Vec<Value> = String::from_utf8(mcp_out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(responses.len(), 2);
    let tools = responses[1]["result"]["tools"]
        .as_array()
        .expect("tools/list array");
    assert_eq!(tools.len(), 50, "expected exact 50 MCP tools");

    let _ = fs::remove_dir_all(&dir);
}
