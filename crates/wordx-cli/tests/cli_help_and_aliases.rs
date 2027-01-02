mod common;

use std::process::{Command, Output};

use common::TempDirGuard;
use serde_json::Value;

fn run_wordx(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_wordx"))
        .args(args)
        .output()
        .expect("failed to execute wordx binary")
}

fn run_wordx_ok(args: &[&str]) -> Output {
    let out = run_wordx(args);
    assert!(
        out.status.success(),
        "wordx {:?} failed (code {:?})\nstdout:\n{}\nstderr:\n{}",
        args,
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    out
}

fn run_wordx_json(args: &[&str]) -> Value {
    let out = run_wordx_ok(args);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.trim().is_empty(),
        "unexpected stderr output for {:?}:\n{stderr}",
        args
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "invalid JSON from wordx {:?}: {e}\nstdout:\n{}",
            args,
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

#[test]
fn root_help_shows_grouped_headings_and_subcommand_help_preserves_ooxml_details() {
    for flag in ["--help", "-h"] {
        let out = run_wordx_ok(&[flag]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        for heading in [
            "Reading & Inspection:",
            "Editing & Review:",
            "Academic Citations, Math & Cross-References:",
            "Formatting & Layout:",
            "Tables, Charts & Embedded Elements:",
            "Validation, Hygiene & Publishing:",
            "Document Files & Utilities:",
        ] {
            assert!(
                stdout.contains(heading),
                "missing heading `{heading}` in `wordx {flag}`:\n{stdout}"
            );
        }
        assert!(
            !stdout.contains("<w:sdt>"),
            "raw XML tag leaked into `wordx {flag}`:\n{stdout}"
        );
        assert!(
            !stdout.contains("core.xml"),
            "archive path leaked into `wordx {flag}`:\n{stdout}"
        );
    }

    // Subcommand --help keeps OOXML details for advanced users
    let widths_help =
        String::from_utf8_lossy(&run_wordx_ok(&["table", "widths", "--help"]).stdout).into_owned();
    assert!(widths_help.contains("w:tblGrid"), "{widths_help}");
    assert!(widths_help.contains("w:tcW"), "{widths_help}");
    assert!(widths_help.contains("twips"), "{widths_help}");

    let props_help =
        String::from_utf8_lossy(&run_wordx_ok(&["table", "props", "--help"]).stdout).into_owned();
    assert!(props_help.contains("tblHeader"), "{props_help}");
    assert!(props_help.contains("cantSplit"), "{props_help}");
    assert!(props_help.contains("tblCellMar"), "{props_help}");

    let meta_help = String::from_utf8_lossy(&run_wordx_ok(&["meta", "--help"]).stdout).into_owned();
    assert!(meta_help.contains("docProps/core.xml"), "{meta_help}");

    let sync_help = String::from_utf8_lossy(&run_wordx_ok(&["sync", "--help"]).stdout).into_owned();
    for sub in ["fields", "frontmatter", "tables", "figures", "xref", "eq"] {
        assert!(
            sync_help.contains(sub),
            "missing `{sub}` in `wordx sync --help`:\n{sync_help}"
        );
    }

    let format_help =
        String::from_utf8_lossy(&run_wordx_ok(&["format", "--help"]).stdout).into_owned();
    assert!(
        format_help.contains("style-import"),
        "missing `style-import` in `wordx format --help`:\n{format_help}"
    );
}

#[test]
fn unified_sync_and_format_style_import_delegate_without_breaking_legacy_commands() {
    let dir = TempDirGuard::create_unique("cli_help_aliases");
    let src = dir.join("source.docx");
    let dst = dir.join("target.docx");
    let src_s = src.to_str().unwrap();
    let dst_s = dst.to_str().unwrap();

    run_wordx_ok(&["new", src_s, "--title", "Unified Alias Test"]);
    run_wordx_ok(&["new", dst_s, "--title", "Target Manuscript"]);

    // 1. Unified `wordx sync ...` dry-run invocations
    let sync_fields = run_wordx_json(&["sync", "fields", src_s, "--dry-run", "--json"]);
    assert!(sync_fields.is_object(), "{sync_fields}");

    let sync_tables = run_wordx_json(&["sync", "tables", src_s, "--dry-run", "--json"]);
    assert!(sync_tables.is_object(), "{sync_tables}");

    let sync_figures = run_wordx_json(&["sync", "figures", src_s, "--dry-run", "--json"]);
    assert!(sync_figures.is_object(), "{sync_figures}");

    let sync_xref = run_wordx_json(&["sync", "xref", src_s, "--dry-run", "--json"]);
    assert!(sync_xref.is_object(), "{sync_xref}");

    let sync_eq = run_wordx_json(&["sync", "eq", src_s, "--dry-run", "--json"]);
    assert!(sync_eq.is_object(), "{sync_eq}");

    let sync_fm = run_wordx_json(&["sync", "frontmatter", src_s, dst_s, "--dry-run", "--json"]);
    assert!(sync_fm.is_object(), "{sync_fm}");

    // 2. Unified `wordx format style-import`
    let fmt_import = run_wordx_json(&[
        "format",
        "style-import",
        dst_s,
        "--from",
        src_s,
        "--dry-run",
        "--json",
    ]);
    assert!(fmt_import.is_object(), "{fmt_import}");

    // 3. Legacy commands remain functional with zero deprecation noise on stderr
    let legacy_fields = run_wordx_json(&["sync-fields", src_s, "--dry-run", "--json"]);
    assert!(legacy_fields.is_object(), "{legacy_fields}");

    let legacy_fm = run_wordx_json(&["sync-frontmatter", src_s, dst_s, "--dry-run", "--json"]);
    assert!(legacy_fm.is_object(), "{legacy_fm}");

    let legacy_table = run_wordx_json(&["table", "sync", src_s, "--dry-run", "--json"]);
    assert!(legacy_table.is_object(), "{legacy_table}");

    let legacy_figure = run_wordx_json(&["figure", "sync", src_s, "--dry-run", "--json"]);
    assert!(legacy_figure.is_object(), "{legacy_figure}");

    let legacy_xref = run_wordx_json(&["xref", "sync", src_s, "--dry-run", "--json"]);
    assert!(legacy_xref.is_object(), "{legacy_xref}");

    let legacy_eq = run_wordx_json(&["eq", "sync", src_s, "--dry-run", "--json"]);
    assert!(legacy_eq.is_object(), "{legacy_eq}");

    let legacy_style = run_wordx_json(&[
        "style",
        "import",
        dst_s,
        "--from",
        src_s,
        "--dry-run",
        "--json",
    ]);
    assert!(legacy_style.is_object(), "{legacy_style}");
}
