use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use clap::ValueEnum;
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use regex::Regex;
use serde::{Deserialize, Serialize};
use wordx_bridge::{WordBridge, select_bridge};
use wordx_cite::{
    CitationKind, DetectedCitation, UnlinkFullReport, UnlinkScope, ZoteroTrackChangeHazard,
    classify_instr, detect_citations_in_part, detect_zotero_track_changes_hazards,
    extract_zotero_metadata, redact_home_path, remove_zotero_prefs, unlink_citations_full,
    validate_citations,
};
use wordx_omml::{compile_latex_to_omml, extract_readable_math, lint_omml};
use wordx_pkg::scaffold::{
    NewDocCoreMetadata, NewDocExtOptions, apply_core_metadata_to_pkg,
    build_scaffold_bytes_with_ext_opts,
};
use wordx_pkg::{
    DocxPackage, DotxInstantiateOpts, NewDocOptions, NewDocPreset, PaperPreset,
    RestoreBackupReport, SaveOptions, SaveReport, create_new_docx, decode_xml_bytes_to_string,
    instantiate_from_dotx, prepare_package_from_dotx, resolve_rel_target_checked,
    restore_session_backup, sha256_file_hex,
};
use wordx_review::{
    AppendMarkdownExtOptions, AppendMarkdownExtReport, AppendMarkdownOptions, BookmarkIssue,
    BrokenHyperlink, DocPrDuplicate, DocStatsReport, EditOptions, FilteredStatsReport, LintIssue,
    LintProfile, LintSeverity, MarkdownImageLimits, MergeBreakKind, MergeOptions, MergePackageRead,
    MergePackageWrite, MergeReport, NoteKind, ParaSelector, PartValidationScan, ReviewError,
    RichMode, ScopeQuery, SecurityAuditReport, StatsFilterOptions, StatsOptions, StatsView,
    TemplateFillOptions, TemplateFillReport, TemplateInspectReport, TemplateValue,
    TextboxReplaceReport, TextboxSelector, append_markdown_to_pkg_ext_with_image_resolver,
    audit_media_references_from_scans, audit_package_security_from_scans, compute_document_stats,
    compute_document_stats_filtered, extract_inline_outline_lvl, fill_templates_in_parts,
    find_duplicate_docpr_ids_from_scans, find_non_hyperlink_rel_error,
    infer_heading_level_from_name, inspect_templates_in_parts_with_opts,
    lint_submission_package_parts, lint_word_windows_refusal_from_scans, list_notes,
    list_textboxes, merge_packages, parse_comments, parse_comments_full,
    parse_styles_heading_levels, read_textbox, replace_textbox_text, resolve_paragraph,
    resolve_rel_target, resolve_section_para_range, source_part_for_rels, sync_app_xml_stats,
    validate_hyperlinks, validate_hyperlinks_from_scan,
};
use wordx_span::{
    DocumentIndex, DocumentStats, ParagraphSpan, decode_attr_lossy, ensure_track_revisions,
    index::decode_w_sym_elem, scan_paragraphs_streaming, verify_well_formed_part_xml,
};

pub(crate) fn collect_open_tag_attr_value_spans(tag: &str) -> Vec<(&str, usize, usize)> {
    let bytes = tag.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() && bytes[i] != b'<' {
        i += 1;
    }
    if i < bytes.len() {
        i += 1;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
    }
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'>' || bytes[i] == b'/' {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let name = &tag[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let q = bytes[i];
        if q != b'"' && q != b'\'' {
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                i += 1;
            }
            continue;
        }
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != q {
            i += 1;
        }
        let val_end = i;
        if i < bytes.len() {
            i += 1;
        }
        out.push((name, val_start, val_end));
    }
    out
}

pub(crate) fn natural_part_sort_key(path: &str) -> (u8, usize, &str) {
    let base = path.rsplit('/').next().unwrap_or(path);
    let kind = if base.starts_with("header") {
        0
    } else if base.starts_with("footer") {
        1
    } else {
        2
    };
    let digits_start = base.find(|c: char| c.is_ascii_digit());
    let num = digits_start
        .and_then(|i| {
            let digits: String = base[i..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            digits.parse::<usize>().ok()
        })
        .unwrap_or(usize::MAX);
    (kind, num, path)
}

pub fn resolve_part_path(part: Option<&str>) -> String {
    match part.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("body") | Some("document") => "word/document.xml".to_string(),
        Some(s) if s.starts_with("word/") => s.to_string(),
        Some(s) if s.ends_with(".xml") => format!("word/{s}"),
        Some(s) => format!("word/{s}.xml"),
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ReadFormat {
    Md,
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReadView {
    Final,
    Original,
    Markup,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ProfileArg {
    General,
    Academic,
    Nature,
    Submission,
}

impl From<ProfileArg> for LintProfile {
    fn from(value: ProfileArg) -> Self {
        match value {
            ProfileArg::General => LintProfile::General,
            ProfileArg::Academic => LintProfile::Academic,
            ProfileArg::Nature => LintProfile::Nature,
            ProfileArg::Submission => LintProfile::Submission,
        }
    }
}

/// Semantic CLI exit codes (`0` = ok, `1` = runtime/I-O/config error,
/// `2` = validation/lint/parity-check failure, `3` = `--if-match` SHA-256 conflict,
/// `4` = CLI usage/argument parse error).
pub const EXIT_OK: u8 = 0;
pub const EXIT_RUNTIME_ERROR: u8 = 1;
pub const EXIT_VALIDATION_OR_LINT_FAIL: u8 = 2;
pub const EXIT_SHA256_CONFLICT: u8 = 3;
pub const EXIT_USAGE_ERROR: u8 = 4;

const VALIDATION_FAIL_MARKER: &str = "document validation failed";
const LINT_THRESHOLD_PREFIX: &str = "lint threshold exceeded";
const CHECK_DIR_FAIL_PREFIX: &str = "check-dir validation/lint failed";

/// Maps a CLI error string to its semantic process exit code (`1`, `2`, or `3`).
pub fn classify_error_exit_code(err: &str) -> u8 {
    let lower = err.to_ascii_lowercase();
    if lower.contains("concurrent modification detected") || err.contains("CONFLICT_SHA256") {
        EXIT_SHA256_CONFLICT
    } else if err == VALIDATION_FAIL_MARKER
        || err.starts_with(LINT_THRESHOLD_PREFIX)
        || err.starts_with(CHECK_DIR_FAIL_PREFIX)
    {
        EXIT_VALIDATION_OR_LINT_FAIL
    } else {
        EXIT_RUNTIME_ERROR
    }
}

/// Severity threshold that causes `wordx lint` or `wordx check-dir` to fail with exit code `2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailOn {
    None,
    Error,
    Warning,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckDirFileResult {
    pub path: String,
    pub status: String,
    pub validate_ok: bool,
    pub validate_errors: usize,
    pub validate_warnings: usize,
    pub lint_errors: usize,
    pub lint_warnings: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckDirReport {
    pub target: String,
    pub profile: LintProfile,
    pub fail_on: FailOn,
    pub recursive: bool,
    pub strict: bool,
    pub total_files: usize,
    pub passed_files: usize,
    pub failed_files: usize,
    pub runtime_error_files: usize,
    pub files: Vec<CheckDirFileResult>,
}

#[derive(Debug, Clone, Default)]
pub struct CommitOptions {
    pub dry_run: bool,
    pub word_sync: bool,
    pub session_backup: bool,
    pub expected_sha256: Option<String>,
    pub diff: bool,
}

#[cfg(any(windows, test))]
fn strip_windows_verbatim_prefix_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if raw
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"\\?\UNC\"))
    {
        return PathBuf::from(format!(r"\\{}", &raw[8..]));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        strip_windows_verbatim_prefix_path(path)
    }
    #[cfg(not(windows))]
    path.to_path_buf()
}

fn normalize_path_for_compare(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return strip_verbatim_prefix(&canon);
    }

    let abs = if path.is_relative() {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    };
    let abs = strip_verbatim_prefix(&abs);

    let mut normalized = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !normalized.pop() && !normalized.has_root() {
                    normalized.push(comp.as_os_str());
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }

    // Canonicalize the deepest existing ancestor so non-existent destinations
    // still match canonicalized relative/symlink/case-variant targets.
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut probe = normalized.as_path();
    loop {
        if probe.as_os_str().is_empty() {
            break;
        }
        if let Ok(canon) = std::fs::canonicalize(probe) {
            let mut out = strip_verbatim_prefix(&canon);
            for part in tail.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (probe.file_name(), probe.parent()) {
            (Some(name), Some(parent)) if !parent.as_os_str().is_empty() => {
                tail.push(name.to_os_string());
                probe = parent;
            }
            _ => break,
        }
    }

    normalized
}

fn is_same_target_path(input: &Path, output: &Path) -> bool {
    if input == output {
        return true;
    }
    let norm_in = normalize_path_for_compare(input);
    let norm_out = normalize_path_for_compare(output);
    #[cfg(windows)]
    {
        norm_in
            .to_string_lossy()
            .eq_ignore_ascii_case(&norm_out.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        norm_in == norm_out
    }
}

pub(crate) fn detect_legacy_compatibility_mode(settings_xml: &str) -> Option<u32> {
    let mut reader = Reader::from_str(settings_xml);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e))
                if e.local_name().as_ref() == "compatSetting" =>
            {
                let mut is_compat_mode = false;
                let mut val_num: Option<u32> = None;
                for attr in e.attributes().flatten() {
                    let local = attr.key.local_name();
                    let val = decode_attr_lossy(&attr);
                    match local.as_ref() {
                        "name" => {
                            if val.trim() == "compatibilityMode" {
                                is_compat_mode = true;
                            }
                        }
                        "val" => {
                            val_num = val.trim().parse::<u32>().ok();
                        }
                        _ => {}
                    }
                }
                if is_compat_mode && val_num.is_some_and(|mode| mode <= 11) {
                    return val_num;
                }
            }
            _ => {}
        }
    }
    None
}

pub(crate) fn legacy_word_sync_compat_warning(pkg: &DocxPackage) -> Option<String> {
    if !pkg.has_part("word/settings.xml") {
        return None;
    }
    let settings_xml = pkg.read_part_string("word/settings.xml").ok()?;
    let mode = detect_legacy_compatibility_mode(&settings_xml)?;
    Some(format!(
        "[wordx WARNING] word/settings.xml declares legacy compatibilityMode={mode} (<=11, Word 2003 mode); if this document has unsaved edits in Word, --word-sync dirty Save() may rewrite newer OOXML features (unmodified open docs skip Save())."
    ))
}

/// Runs the Triple Pre-Write Gate (`DocumentIndex::parse` + `mc:Ignorable` +
/// `validate_citations`) and atomically saves `pkg` (with optional `--word-sync`).
pub fn commit_package(
    pkg: &mut DocxPackage,
    input: &Path,
    output: &Path,
    track_used: bool,
    opts: CommitOptions,
) -> Result<Option<SaveReport>, String> {
    commit_package_with_bridge(pkg, input, output, track_used, opts, None)
}

fn commit_package_with_bridge(
    pkg: &mut DocxPackage,
    input: &Path,
    output: &Path,
    track_used: bool,
    opts: CommitOptions,
    test_bridge: Option<&dyn WordBridge>,
) -> Result<Option<SaveReport>, String> {
    if track_used && pkg.has_part("word/settings.xml") {
        let settings_xml = pkg
            .read_part_string("word/settings.xml")
            .map_err(|e| e.to_string())?;
        if let Some(updated_settings) =
            ensure_track_revisions(&settings_xml).map_err(|e| e.to_string())?
        {
            pkg.set_part_string("word/settings.xml", &updated_settings);
        }
    }

    let modified_parts: Vec<String> = pkg
        .modified_part_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    let doc_xml_modified = modified_parts.iter().any(|p| p == "word/document.xml");
    let doc_rels_modified = modified_parts
        .iter()
        .any(|p| p == "word/_rels/document.xml.rels");

    let mut doc_hyperlink_rids: Option<Vec<String>> = None;
    if doc_xml_modified {
        let doc_xml = pkg
            .read_part_string("word/document.xml")
            .map_err(|e| e.to_string())?;
        let collect_hlinks = pkg.has_part("word/_rels/document.xml.rels");
        let (idx, hlink_rids) =
            parse_part_index_strict_counted("word/document.xml", &doc_xml, collect_hlinks)
                .map_err(|e| format!("pre-write gate blocked save: word/document.xml: {e}"))?;
        if !idx.ignorable_ok {
            return Err(format!(
                "pre-write gate blocked save: missing mc:Ignorable namespaces {:?}",
                idx.missing_ignorable_prefixes
            ));
        }
        let cite_rep = validate_citations(&doc_xml, &idx);
        let zotero_track_changes_hazards = detect_zotero_track_changes_hazards(&doc_xml, &idx);
        if !zotero_track_changes_hazards.is_empty() {
            eprintln!(
                "[wordx WARNING] {} Zotero citation field(s) nested inside Track Changes (<w:ins>/<w:del>); Zotero may fail to refresh.",
                zotero_track_changes_hazards.len()
            );
        }
        if !cite_rep.is_ok() {
            return Err(format!(
                "pre-write gate blocked save: {} corrupted citation field(s) (first: {})",
                cite_rep.errors.len(),
                cite_rep.errors[0].message
            ));
        }
        doc_hyperlink_rids = Some(hlink_rids);
    }

    for part in &modified_parts {
        let part = part.as_str();
        if part == "word/document.xml" {
            continue;
        }
        if part.ends_with(".xml") || part.ends_with(".rels") {
            let xml = pkg
                .read_part_string(part)
                .map_err(|e| format!("pre-write gate blocked save: {part}: {e}"))?;
            if part.ends_with(".xml") {
                if part == "word/footnotes.xml" || part == "word/endnotes.xml" {
                    let (p_idx, _) = parse_part_index_strict_counted(part, &xml, false)
                        .map_err(|e| format!("pre-write gate blocked save: {part}: {e}"))?;
                    if !p_idx.ignorable_ok {
                        return Err(format!(
                            "pre-write gate blocked save: {part}: missing mc:Ignorable namespaces {:?}",
                            p_idx.missing_ignorable_prefixes
                        ));
                    }
                    let note_cite_rep = validate_citations(&xml, &p_idx);
                    if !note_cite_rep.is_ok() {
                        return Err(format!(
                            "pre-write gate blocked save: {part}: {} corrupted citation field(s) (first: {})",
                            note_cite_rep.errors.len(),
                            note_cite_rep.errors[0].message
                        ));
                    }
                } else if part.starts_with("word/header")
                    || part.starts_with("word/footer")
                    || part == "word/comments.xml"
                {
                    let (p_idx, _) = parse_part_index_strict_counted(part, &xml, false)
                        .map_err(|e| format!("pre-write gate blocked save: {part}: {e}"))?;
                    if !p_idx.ignorable_ok {
                        return Err(format!(
                            "pre-write gate blocked save: {part}: missing mc:Ignorable namespaces {:?}",
                            p_idx.missing_ignorable_prefixes
                        ));
                    }
                } else {
                    if let Err(e) = check_xml_well_formed(&xml) {
                        return Err(format!("pre-write gate blocked save: {part}: {e}"));
                    }
                    if let Err(e) = check_root_mc_ignorable(&xml) {
                        return Err(format!("pre-write gate blocked save: {part}: {e}"));
                    }
                    if part == "docProps/core.xml" {
                        let mut core_errors = Vec::new();
                        validate_core_properties_xml(&xml, &mut core_errors);
                        if !core_errors.is_empty() {
                            return Err(format!(
                                "pre-write gate blocked save: {}",
                                core_errors.join("; ")
                            ));
                        }
                    } else if part == "docProps/app.xml" {
                        let mut app_errors = Vec::new();
                        validate_app_properties_xml(&xml, &mut app_errors);
                        if !app_errors.is_empty() {
                            return Err(format!(
                                "pre-write gate blocked save: {}",
                                app_errors.join("; ")
                            ));
                        }
                    }
                }
            } else {
                if let Err(e) = check_xml_well_formed(&xml) {
                    return Err(format!("pre-write gate blocked save: {part}: {e}"));
                }
                let mut rel_errors = Vec::new();
                validate_rels_targets(part, &xml, &mut rel_errors);
                if !rel_errors.is_empty() {
                    return Err(format!(
                        "pre-write gate blocked save: {part}: {}",
                        rel_errors.join("; ")
                    ));
                }
            }
        }
    }

    if (doc_xml_modified || doc_rels_modified) && pkg.has_part("word/_rels/document.xml.rels") {
        let rels_xml = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .map_err(|e| {
                format!("pre-write gate blocked save: word/_rels/document.xml.rels: {e}")
            })?;
        if let Some(ref hlink_rids) = doc_hyperlink_rids {
            if let Some(reason) = find_non_hyperlink_rel_error(hlink_rids, &rels_xml) {
                return Err(format!(
                    "pre-write gate blocked save: word/document.xml: {reason}"
                ));
            }
        } else {
            let doc_xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            record_part_xml_parse("word/document.xml");
            for broken in validate_hyperlinks(&doc_xml, &rels_xml) {
                if broken.reason.contains("non-hyperlink Type") {
                    return Err(format!(
                        "pre-write gate blocked save: word/document.xml: {}",
                        broken.reason
                    ));
                }
            }
        }
    }

    if opts.diff {
        let diff_preview = build_package_diff_preview(input, pkg)?;
        if !diff_preview.is_empty() {
            let escaped = crate::output::escape_terminal_multiline(&diff_preview);
            let json_active = std::env::args_os().any(|a| a == "--json");
            if json_active {
                eprintln!("{escaped}");
            } else {
                println!("{escaped}");
            }
        }
    }

    if opts.word_sync
        && let Some(warn) = legacy_word_sync_compat_warning(pkg)
    {
        eprintln!("{warn}");
    }

    if opts.dry_run {
        if let Some(ref expected) = opts.expected_sha256 {
            let expected_norm = expected.trim().to_ascii_lowercase();
            let actual = if output.exists() {
                sha256_file_hex(output).map_err(|e| e.to_string())?
            } else {
                "<missing>".to_string()
            };
            if actual != expected_norm {
                return Err(wordx_pkg::PkgError::ConcurrentModification {
                    expected: expected_norm,
                    actual,
                }
                .to_string());
            }
        }
        return Ok(None);
    }

    let in_place = is_same_target_path(input, output);
    let owned_bridge = if opts.word_sync && in_place && test_bridge.is_none() {
        Some(select_bridge(true))
    } else {
        None
    };
    let bridge: Option<&dyn WordBridge> = if opts.word_sync && in_place {
        test_bridge.or(owned_bridge.as_deref())
    } else {
        None
    };

    let pre_close_sha256 = if bridge.is_some() && opts.expected_sha256.is_some() && output.exists()
    {
        Some(sha256_file_hex(output).map_err(|e| e.to_string())?)
    } else {
        None
    };

    let was_open = if let Some(b) = bridge {
        b.save_and_close(output).map_err(|e| e.to_string())?
    } else {
        false
    };

    let expected_sha256 = opts.expected_sha256;
    let save_res: Result<SaveReport, String> = (|| {
        if let Some(pre_sha) = pre_close_sha256.as_deref() {
            let post_sha = if output.exists() {
                sha256_file_hex(output).map_err(|e| e.to_string())?
            } else {
                "<missing>".to_string()
            };
            if post_sha != pre_sha {
                return Err(format!(
                    "concurrent modification detected (CONFLICT_SHA256): Word save_and_close modified on-disk document (pre-close sha256 '{pre_sha}', post-close sha256 '{post_sha}')"
                ));
            }
        }

        pkg.save_atomic(
            output,
            SaveOptions {
                session_backup: opts.session_backup && in_place,
                strip_quarantine: true,
                expected_sha256,
            },
        )
        .map_err(|e| e.to_string())
    })();

    match save_res {
        Ok(rep) => {
            if was_open && let Some(b) = bridge {
                b.reopen(output).map_err(|e| e.to_string())?;
            }
            Ok(Some(rep))
        }
        Err(err) => {
            if was_open && let Some(b) = bridge {
                let _ = b.reopen(output);
            }
            Err(err)
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UndoReport {
    pub target: String,
    pub backup_path: String,
    pub dry_run: bool,
    pub backup_sha256: String,
    pub backup_bytes: u64,
    pub target_sha256_before: Option<String>,
    pub target_bytes_before: Option<u64>,
    pub target_sha256_after: Option<String>,
    pub target_bytes_after: Option<u64>,
    pub word_reopened: bool,
}

pub fn apply_undo_with_bridge(
    file: &Path,
    expected_sha256: Option<&str>,
    dry_run: bool,
    word_sync: bool,
    test_bridge: Option<&dyn WordBridge>,
) -> Result<UndoReport, String> {
    if dry_run {
        let rep = restore_session_backup(file, expected_sha256, true).map_err(|e| e.to_string())?;
        return Ok(UndoReport {
            target: rep.target.display().to_string(),
            backup_path: rep.backup_path.display().to_string(),
            dry_run: true,
            backup_sha256: rep.backup_sha256,
            backup_bytes: rep.backup_bytes,
            target_sha256_before: rep.target_sha256_before,
            target_bytes_before: rep.target_bytes_before,
            target_sha256_after: rep.target_sha256_after,
            target_bytes_after: rep.target_bytes_after,
            word_reopened: false,
        });
    }

    let owned_bridge = if word_sync && test_bridge.is_none() {
        Some(select_bridge(true))
    } else {
        None
    };
    let bridge: Option<&dyn WordBridge> = if word_sync {
        test_bridge.or(owned_bridge.as_deref())
    } else {
        None
    };

    let pre_close_sha256 = if bridge.is_some() && expected_sha256.is_some() && file.exists() {
        Some(sha256_file_hex(file).map_err(|e| e.to_string())?)
    } else {
        None
    };

    let was_open = if let Some(b) = bridge {
        b.save_and_close(file).map_err(|e| e.to_string())?
    } else {
        false
    };

    let restore_res: Result<RestoreBackupReport, String> = (|| {
        if let Some(pre_sha) = pre_close_sha256.as_deref() {
            let post_sha = if file.exists() {
                sha256_file_hex(file).map_err(|e| e.to_string())?
            } else {
                "<missing>".to_string()
            };
            if post_sha != pre_sha {
                return Err(format!(
                    "concurrent modification detected (CONFLICT_SHA256): Word save_and_close modified on-disk document (pre-close sha256 '{pre_sha}', post-close sha256 '{post_sha}')"
                ));
            }
        }
        restore_session_backup(file, expected_sha256, false).map_err(|e| e.to_string())
    })();

    match restore_res {
        Ok(rep) => {
            if was_open && let Some(b) = bridge {
                b.reopen(file).map_err(|e| e.to_string())?;
            }
            Ok(UndoReport {
                target: rep.target.display().to_string(),
                backup_path: rep.backup_path.display().to_string(),
                dry_run: false,
                backup_sha256: rep.backup_sha256,
                backup_bytes: rep.backup_bytes,
                target_sha256_before: rep.target_sha256_before,
                target_bytes_before: rep.target_bytes_before,
                target_sha256_after: rep.target_sha256_after,
                target_bytes_after: rep.target_bytes_after,
                word_reopened: was_open,
            })
        }
        Err(err) => {
            if was_open && let Some(b) = bridge {
                let _ = b.reopen(file);
            }
            Err(err)
        }
    }
}

pub fn cmd_undo(
    file: &Path,
    expected_sha256: Option<&str>,
    dry_run: bool,
    word_sync: bool,
    json_out: bool,
) -> Result<(), String> {
    let rep = apply_undo_with_bridge(file, expected_sha256, dry_run, word_sync, None)?;
    if json_out {
        crate::output::emit_write_json_with_hashes(
            &rep,
            &crate::output::WriteHashes {
                sha256_before: rep.target_sha256_before.clone(),
                sha256_after: rep.target_sha256_after.clone(),
            },
        )?;
    } else if rep.dry_run {
        println!(
            "[DRY-RUN] Would restore {} from {} ({} bytes, sha256={}).",
            rep.target, rep.backup_path, rep.backup_bytes, rep.backup_sha256
        );
    } else {
        let reopen_note = if rep.word_reopened {
            " (reopened in Word)"
        } else {
            ""
        };
        println!(
            "[OK] Restored {} from {} ({} bytes, sha256={}){}.",
            rep.target, rep.backup_path, rep.backup_bytes, rep.backup_sha256, reopen_note
        );
    }
    Ok(())
}

/// Strips comment anchors/references from all reviewable parts and removes
/// comment parts/relationships/overrides from `pkg`.
pub fn strip_comments_from_package(pkg: &mut DocxPackage) -> Result<usize, String> {
    crate::review_cmds::strip_comments_in_package_parts(pkg, None)
}

#[derive(Debug, Serialize)]
pub struct InspectReport {
    pub path: String,
    pub sha256: String,
    pub parts_count: usize,
    pub media_count: usize,
    pub headers_footers_count: usize,
    pub namespaces_count: usize,
    pub mc_ignorable_count: usize,
    pub ignorable_ok: bool,
    pub missing_ignorable_prefixes: Vec<String>,
    pub paragraphs: usize,
    pub tables: usize,
    pub drawings: usize,
    pub inline_omath: usize,
    pub display_omath_para: usize,
    pub revisions_ins: usize,
    pub revisions_del: usize,
    pub revision_max_id: u64,
    pub revision_authors: Vec<String>,
    pub comments_count: usize,
    pub citations_zotero_items: usize,
    pub citations_zotero_bibs: usize,
    pub citations_endnote: usize,
    pub citations_mendeley: usize,
    pub citations_noteexpress: usize,
    pub citations_valid: bool,
    pub citation_errors_count: usize,
    #[serde(default)]
    pub fields_count: usize,
    #[serde(default)]
    pub fast: bool,
}

fn package_part_summary(pkg: &DocxPackage) -> (String, usize, usize, usize) {
    let sha256 = pkg.sha256_hex();
    let parts = pkg.part_names();
    let parts_count = parts.iter().filter(|p| !p.ends_with('/')).count();
    let media_count = parts
        .iter()
        .filter(|p| p.starts_with("word/media/") && !p.ends_with('/'))
        .count();
    let headers_footers_count = parts
        .iter()
        .filter(|p| {
            (p.starts_with("word/header") || p.starts_with("word/footer")) && !p.ends_with('/')
        })
        .count();
    (sha256, parts_count, media_count, headers_footers_count)
}

pub fn build_inspect_report_from_cached(
    path: &Path,
    pkg: &DocxPackage,
    doc_xml: &str,
    idx: &DocumentIndex,
) -> Result<InspectReport, String> {
    let (sha256, parts_count, media_count, headers_footers_count) = package_part_summary(pkg);
    let cite_rep = validate_citations(doc_xml, idx);
    let comments_count = if pkg.has_part("word/comments.xml") {
        let cxml = pkg
            .read_part_string("word/comments.xml")
            .map_err(|e| e.to_string())?;
        parse_comments(&cxml).map(|c| c.len()).unwrap_or(0)
    } else {
        0
    };

    let inline_omath = idx.math_spans.iter().filter(|m| !m.is_display).count();
    let display_omath_para = idx.math_spans.iter().filter(|m| m.is_display).count();

    Ok(InspectReport {
        path: path.display().to_string(),
        sha256,
        parts_count,
        media_count,
        headers_footers_count,
        namespaces_count: idx.namespaces.len(),
        mc_ignorable_count: idx.mc_ignorable.len(),
        ignorable_ok: idx.ignorable_ok,
        missing_ignorable_prefixes: idx.missing_ignorable_prefixes.clone(),
        paragraphs: idx.paragraphs.len(),
        tables: idx.tables.len(),
        drawings: idx.drawing_count,
        inline_omath,
        display_omath_para,
        revisions_ins: idx.revision_stats.ins_count,
        revisions_del: idx.revision_stats.del_count,
        revision_max_id: idx.revision_stats.max_id,
        revision_authors: idx.revision_stats.authors.clone(),
        comments_count,
        citations_zotero_items: cite_rep.zotero_items,
        citations_zotero_bibs: cite_rep.zotero_bibs,
        citations_endnote: cite_rep.endnote_cites,
        citations_mendeley: cite_rep.mendeley_cites,
        citations_noteexpress: cite_rep.noteexpress_cites,
        citations_valid: cite_rep.is_ok(),
        citation_errors_count: cite_rep.errors.len(),
        fields_count: idx.fields.len(),
        fast: false,
    })
}

pub fn build_inspect_report(path: &Path) -> Result<InspectReport, String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    build_inspect_report_from_cached(path, &pkg, &doc_xml, &idx)
}

/// Fast single-pass streaming inspection bypassing full `DocumentIndex` construction
/// and full citation validation.
pub fn build_inspect_report_fast(path: &Path) -> Result<InspectReport, String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let (sha256, parts_count, media_count, headers_footers_count) = package_part_summary(&pkg);
    let doc_bytes = pkg
        .read_part_bytes("word/document.xml")
        .map_err(|e| e.to_string())?;
    let stats = DocumentStats::scan_streaming(&doc_bytes).map_err(|e| e.to_string())?;
    let comments_count = if pkg.has_part("word/comments.xml") {
        let cbytes = pkg
            .read_part_bytes("word/comments.xml")
            .map_err(|e| e.to_string())?;
        DocumentStats::scan_streaming(&cbytes)
            .map(|s| s.comments_count)
            .unwrap_or(0)
    } else {
        0
    };

    Ok(InspectReport {
        path: path.display().to_string(),
        sha256,
        parts_count,
        media_count,
        headers_footers_count,
        namespaces_count: stats.namespaces_count,
        mc_ignorable_count: stats.mc_ignorable_count,
        ignorable_ok: stats.ignorable_ok,
        missing_ignorable_prefixes: stats.missing_ignorable_prefixes,
        paragraphs: stats.paragraphs,
        tables: stats.tables,
        drawings: stats.drawings,
        inline_omath: stats.inline_omath,
        display_omath_para: stats.display_omath_para,
        revisions_ins: stats.ins_count,
        revisions_del: stats.del_count,
        revision_max_id: stats.revision_max_id,
        revision_authors: stats.revision_authors,
        comments_count,
        citations_zotero_items: 0,
        citations_zotero_bibs: 0,
        citations_endnote: 0,
        citations_mendeley: 0,
        citations_noteexpress: 0,
        citations_valid: true,
        citation_errors_count: 0,
        fields_count: stats.fields,
        fast: true,
    })
}

pub fn cmd_inspect(path: &Path, fast: bool, json_out: bool) -> Result<(), String> {
    let report = if fast {
        build_inspect_report_fast(path)?
    } else {
        build_inspect_report(path)?
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "File: {}",
            crate::output::escape_terminal_text(&report.path)
        );
        println!("SHA-256: {}", report.sha256);
        println!(
            "Package: {} parts ({} media, {} headers/footers) | Namespaces: {} (mc:Ignorable {} prefixes, ok={})",
            report.parts_count,
            report.media_count,
            report.headers_footers_count,
            report.namespaces_count,
            report.mc_ignorable_count,
            report.ignorable_ok
        );
        println!(
            "Structure: {} paragraphs, {} tables, {} drawings",
            report.paragraphs, report.tables, report.drawings
        );
        println!(
            "Math (OMML): {} inline <m:oMath>, {} display <m:oMathPara>",
            report.inline_omath, report.display_omath_para
        );
        println!(
            "Review: {} <w:ins>, {} <w:del> (max_id={}), {} comments",
            report.revisions_ins,
            report.revisions_del,
            report.revision_max_id,
            report.comments_count
        );
        if report.fast {
            println!(
                "Citations: skipped in --fast mode (complex fields={})",
                report.fields_count
            );
        } else {
            println!(
                "Citations: Zotero={} item + {} bibl | EndNote={} | Mendeley={} | NoteExpress={} | valid={}",
                report.citations_zotero_items,
                report.citations_zotero_bibs,
                report.citations_endnote,
                report.citations_mendeley,
                report.citations_noteexpress,
                report.citations_valid
            );
        }
    }
    Ok(())
}

#[inline]
fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParaView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    pub index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub para_id: Option<String>,
    pub style: Option<String>,
    pub in_table: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_idx: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_idx: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub col_idx: Option<usize>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_comments: bool,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchHitItem {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    pub para_idx: usize,
    pub in_table: bool,
    pub style: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PaginatedResult<T> {
    pub total: usize,
    pub returned: usize,
    pub offset: usize,
    pub limit: usize,
    pub max_bytes: usize,
    pub truncated: bool,
    pub has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_range: Option<String>,
    pub items: Vec<T>,
}

pub fn paginate_items<T: Serialize>(
    all_items: Vec<T>,
    offset: usize,
    limit: usize,
    max_bytes: usize,
) -> PaginatedResult<T> {
    let total = all_items.len();
    let eff_limit = limit.max(1);
    let mut items = Vec::new();
    let mut bytes_used = 0usize;
    let mut has_more = false;

    for item in all_items.into_iter().skip(offset) {
        let item_bytes = serde_json::to_string(&item)
            .map(|s| s.len() + 1)
            .unwrap_or(0);
        if !items.is_empty() && (items.len() >= eff_limit || bytes_used + item_bytes > max_bytes) {
            has_more = true;
            break;
        }
        bytes_used += item_bytes;
        items.push(item);
    }

    let returned = items.len();
    let next_offset = if has_more {
        Some(offset + returned)
    } else {
        None
    };

    PaginatedResult {
        total,
        returned,
        offset,
        limit: eff_limit,
        max_bytes,
        truncated: has_more,
        has_more,
        next_offset,
        next_range: None,
        items,
    }
}

#[allow(clippy::too_many_arguments)]
fn evaluate_search_para(
    para_idx: usize,
    in_table: bool,
    style: Option<&str>,
    para_xml: &str,
    final_text: &str,
    original_text: &str,
    has_math: bool,
    has_citations: bool,
    has_drawings: bool,
    pattern: &str,
    re: Option<&Regex>,
    view: ReadView,
) -> Option<SearchHitItem> {
    if view != ReadView::Markup && !has_math && !has_citations && !has_drawings {
        let candidate = match view {
            ReadView::Final => final_text,
            ReadView::Original => original_text,
            ReadView::Markup => unreachable!(),
        };
        let matched = match re {
            Some(r) => r.is_match(candidate),
            None => candidate.contains(pattern),
        };
        if !matched {
            return None;
        }
        let rendered = render_paragraph_compact(para_xml, view);
        Some(SearchHitItem {
            part: None,
            para_idx,
            in_table,
            style: style.map(str::to_string),
            text: rendered,
        })
    } else {
        let rendered = render_paragraph_compact(para_xml, view);
        let matched = match re {
            Some(r) => r.is_match(&rendered),
            None => rendered.contains(pattern),
        };
        matched.then(|| SearchHitItem {
            part: None,
            para_idx,
            in_table,
            style: style.map(str::to_string),
            text: rendered,
        })
    }
}

/// Fast-path paragraph search over a pre-parsed `DocumentIndex`.
pub fn search_paragraphs(
    doc_xml: &str,
    idx: &DocumentIndex,
    pattern: &str,
    use_regex: bool,
    view: ReadView,
) -> Result<Vec<SearchHitItem>, String> {
    let re = if use_regex {
        Some(Regex::new(pattern).map_err(|e| format!("invalid regex '{pattern}': {e}"))?)
    } else {
        None
    };

    let mut hits = Vec::new();
    for p in &idx.paragraphs {
        if let Some(hit) = evaluate_search_para(
            p.index,
            p.in_table,
            p.style.as_deref(),
            p.span.slice(doc_xml),
            &p.final_text,
            &p.original_text,
            p.has_math,
            p.has_citations,
            p.has_drawings,
            pattern,
            re.as_ref(),
            view,
        ) {
            hits.push(hit);
        }
    }

    Ok(hits)
}

/// Single-pass streaming paragraph search skipping `DocumentIndex` allocation while preserving
/// exact `p0, p1, ...` indices, regex/view semantics, and `render_paragraph_compact` output parity.
pub fn search_paragraphs_streaming(
    xml_bytes: &[u8],
    pattern: &str,
    use_regex: bool,
    view: ReadView,
) -> Result<Vec<SearchHitItem>, String> {
    let re = if use_regex {
        Some(Regex::new(pattern).map_err(|e| format!("invalid regex '{pattern}': {e}"))?)
    } else {
        None
    };

    let mut hits = Vec::new();
    scan_paragraphs_streaming(xml_bytes, |p| {
        if let Some(hit) = evaluate_search_para(
            p.index,
            p.in_table,
            p.style,
            p.para_xml,
            p.final_text,
            p.original_text,
            p.has_math,
            p.has_citations,
            p.has_drawings,
            pattern,
            re.as_ref(),
            view,
        ) {
            hits.push(hit);
        }
        Ok(())
    })
    .map_err(|e| e.to_string())?;
    hits.sort_by_key(|h| h.para_idx);

    Ok(hits)
}

/// Collects searchable OOXML story parts in deterministic document order:
/// `word/document.xml`, `word/header*.xml`, `word/footer*.xml`,
/// `word/footnotes.xml`, `word/endnotes.xml`, and `word/comments.xml`.
pub fn collect_searchable_parts(pkg: &DocxPackage) -> Vec<String> {
    let part_names = pkg.part_names();
    let mut parts = Vec::new();
    if pkg.has_part("word/document.xml") {
        parts.push("word/document.xml".to_string());
    }
    let mut headers: Vec<String> = part_names
        .iter()
        .filter(|p| p.starts_with("word/header") && p.ends_with(".xml"))
        .cloned()
        .collect();
    headers.sort_by(|a, b| natural_part_sort_key(a).cmp(&natural_part_sort_key(b)));
    parts.extend(headers);

    let mut footers: Vec<String> = part_names
        .iter()
        .filter(|p| p.starts_with("word/footer") && p.ends_with(".xml"))
        .cloned()
        .collect();
    footers.sort_by(|a, b| natural_part_sort_key(a).cmp(&natural_part_sort_key(b)));
    parts.extend(footers);

    for tail in [
        "word/footnotes.xml",
        "word/endnotes.xml",
        "word/comments.xml",
    ] {
        if pkg.has_part(tail) {
            parts.push(tail.to_string());
        }
    }
    parts
}

/// Searches either a single resolved part or `--part all` across body, headers, footers,
/// footnotes, endnotes, and comments, tagging `part` on every returned match.
#[cfg(test)]
pub fn search_docx_parts(
    pkg: &DocxPackage,
    cached_doc: Option<(&str, &DocumentIndex)>,
    part: Option<&str>,
    pattern: &str,
    use_regex: bool,
    view: ReadView,
) -> Result<Vec<SearchHitItem>, String> {
    search_docx_parts_with_section(pkg, cached_doc, part, None, pattern, use_regex, view)
}

/// Searches paragraphs in a single part or `--part all`, optionally scoped to `--section <HEADING>`.
#[cfg(test)]
pub fn search_docx_parts_with_section(
    pkg: &DocxPackage,
    cached_doc: Option<(&str, &DocumentIndex)>,
    part: Option<&str>,
    section: Option<&str>,
    pattern: &str,
    use_regex: bool,
    view: ReadView,
) -> Result<Vec<SearchHitItem>, String> {
    let scope = ScopeQuery {
        section: section
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        ..Default::default()
    };
    search_docx_parts_with_scope(
        pkg, cached_doc, part, None, &scope, pattern, use_regex, view,
    )
}

/// Searches paragraphs in a single part or `--part all`, optionally scoped by `range` and [`ScopeQuery`].
#[allow(clippy::too_many_arguments)]
pub fn search_docx_parts_with_scope(
    pkg: &DocxPackage,
    cached_doc: Option<(&str, &DocumentIndex)>,
    part: Option<&str>,
    range: Option<&str>,
    scope: &ScopeQuery,
    pattern: &str,
    use_regex: bool,
    view: ReadView,
) -> Result<Vec<SearchHitItem>, String> {
    let is_all = part
        .map(str::trim)
        .is_some_and(|s| s.eq_ignore_ascii_case("all"));
    if is_all && (!scope.is_empty() || range.is_some()) {
        return Err(
            "--para/--range/--section/--style/--contains/--body-only/--headings-only/--tables-only cannot be combined with --part all (omit --part or specify a single part)"
                .to_string(),
        );
    }

    if !scope.is_empty() || range.is_some() {
        let target = resolve_part_path(part);
        let styles_xml = if pkg.has_part("word/styles.xml") {
            Some(
                pkg.read_part_string("word/styles.xml")
                    .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };
        let mut owned_xml: Option<String> = None;
        let mut owned_idx: Option<DocumentIndex> = None;
        let (doc_xml, doc_idx): (&str, &DocumentIndex) = if target == "word/document.xml"
            && let Some((cached_xml, cached_idx)) = cached_doc
        {
            (cached_xml, cached_idx)
        } else {
            let xml = pkg.read_part_string(&target).map_err(|e| e.to_string())?;
            let idx = DocumentIndex::parse(&xml).map_err(|e| e.to_string())?;
            (owned_xml.insert(xml).as_str(), owned_idx.insert(idx))
        };

        let mut indices = scope
            .resolve(doc_xml, styles_xml.as_deref(), doc_idx)
            .map_err(|e| e.to_string())?;
        if let Some(r) = range {
            let (rs, re_excl) = parse_range(Some(r), doc_idx.paragraphs.len())?;
            indices.retain(|&i| i >= rs && i < re_excl);
        }
        let re = if use_regex {
            Some(Regex::new(pattern).map_err(|e| format!("invalid regex '{pattern}': {e}"))?)
        } else {
            None
        };
        let mut hits = Vec::new();
        for p_idx in indices {
            let p = &doc_idx.paragraphs[p_idx];
            if let Some(mut hit) = evaluate_search_para(
                p.index,
                p.in_table,
                p.style.as_deref(),
                p.span.slice(doc_xml),
                &p.final_text,
                &p.original_text,
                p.has_math,
                p.has_citations,
                p.has_drawings,
                pattern,
                re.as_ref(),
                view,
            ) {
                hit.part = Some(target.clone());
                hits.push(hit);
            }
        }
        return Ok(hits);
    }

    let targets = if is_all {
        collect_searchable_parts(pkg)
    } else {
        vec![resolve_part_path(part)]
    };

    let mut all_hits = Vec::new();
    for target in targets {
        let mut part_hits = if target == "word/document.xml"
            && let Some((doc_xml, doc_idx)) = cached_doc
        {
            search_paragraphs(doc_xml, doc_idx, pattern, use_regex, view)?
        } else {
            let xml = pkg.read_part_string(&target).map_err(|e| e.to_string())?;
            search_paragraphs_streaming(xml.as_bytes(), pattern, use_regex, view)?
        };
        for h in &mut part_hits {
            h.part = Some(target.clone());
        }
        all_hits.extend(part_hits);
    }
    Ok(all_hits)
}

#[derive(Debug, Clone, Serialize)]
pub struct OutlineHeading {
    pub p_idx: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub para_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    pub level: u8,
    pub text: String,
    pub end_p_idx: usize,
    pub para_count: usize,
    pub table_count: usize,
    pub figure_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct OutlineReport {
    pub part: String,
    pub total_paragraphs: usize,
    pub total_tables: usize,
    pub total_figures: usize,
    pub section_count: usize,
    pub headings: Vec<OutlineHeading>,
}

pub fn build_outline_report(
    pkg: &DocxPackage,
    part: Option<&str>,
) -> Result<OutlineReport, String> {
    build_outline_report_with_predecoded(pkg, part, None)
}

pub fn build_outline_report_with_predecoded(
    pkg: &DocxPackage,
    part: Option<&str>,
    predecoded_doc: Option<(&str, &DocumentIndex)>,
) -> Result<OutlineReport, String> {
    let part_path = resolve_part_path(part);
    let owned_doc_xml: String;
    let owned_idx: DocumentIndex;
    let (doc_xml, idx, styles_xml) = if part_path == "word/document.xml"
        && let Some((pre_xml, pre_idx)) = predecoded_doc
    {
        let styles = if pkg.has_part("word/styles.xml") {
            Some(
                pkg.read_part_string("word/styles.xml")
                    .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };
        (pre_xml, pre_idx, styles)
    } else {
        let mut batch = pkg
            .read_parts_batch_strings(&[part_path.as_str(), "word/styles.xml"])
            .map_err(|e| e.to_string())?;
        owned_doc_xml = batch
            .remove(&part_path)
            .ok_or_else(|| format!("missing required OOXML part: {part_path}"))?;
        owned_idx = if part_path == "word/document.xml" {
            parse_doc_index_counted(&owned_doc_xml)?
        } else {
            parse_part_index_counted(&part_path, &owned_doc_xml)?
        };
        let styles = batch.remove("word/styles.xml");
        (owned_doc_xml.as_str(), &owned_idx, styles)
    };
    let style_levels = styles_xml
        .as_deref()
        .map(parse_styles_heading_levels)
        .unwrap_or_default();

    struct RawHeading {
        p_idx: usize,
        para_id: Option<String>,
        style: Option<String>,
        level: u8,
        text: String,
    }

    let mut raw_headings = Vec::new();
    for p in &idx.paragraphs {
        let lvl = extract_inline_outline_lvl(p.span.slice(&doc_xml)).or_else(|| {
            p.style.as_deref().and_then(|st| {
                style_levels
                    .get(st)
                    .copied()
                    .or_else(|| infer_heading_level_from_name(st))
            })
        });
        let Some(level) = lvl else {
            continue;
        };
        let text = p.final_text.trim().to_string();
        if text.is_empty() {
            continue;
        }
        raw_headings.push(RawHeading {
            p_idx: p.index,
            para_id: p.para_id.clone(),
            style: p.style.clone(),
            level,
            text,
        });
    }

    let last_p_idx = idx.paragraphs.len().saturating_sub(1);
    let mut headings = Vec::with_capacity(raw_headings.len());
    for (i, h) in raw_headings.iter().enumerate() {
        let mut end_p_idx = last_p_idx;
        for next in raw_headings.iter().skip(i + 1) {
            if next.level <= h.level {
                end_p_idx = next.p_idx.saturating_sub(1);
                break;
            }
        }
        let end_p_idx = end_p_idx.max(h.p_idx);
        let slice = if idx.paragraphs.is_empty() {
            &[][..]
        } else {
            &idx.paragraphs[h.p_idx..=end_p_idx]
        };
        let mut seen_tables = BTreeSet::new();
        let mut figure_count = 0usize;
        for p in slice {
            if let Some(ti) = p.table_idx {
                seen_tables.insert(ti);
            }
            if p.has_drawings {
                figure_count += 1;
            }
        }
        headings.push(OutlineHeading {
            p_idx: h.p_idx,
            para_id: h.para_id.clone(),
            style: h.style.clone(),
            level: h.level,
            text: h.text.clone(),
            end_p_idx,
            para_count: slice.len(),
            table_count: seen_tables.len(),
            figure_count,
        });
    }

    Ok(OutlineReport {
        part: part_path,
        total_paragraphs: idx.paragraphs.len(),
        total_tables: idx.tables.len(),
        total_figures: idx.drawing_count,
        section_count: headings.len(),
        headings,
    })
}

#[derive(Debug, Serialize)]
pub struct StatsCliReport {
    #[serde(flatten)]
    pub stats: DocStatsReport,
    pub app_xml_synced: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excluded_paragraphs: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excluded_words: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_sections_matched: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_section: Option<String>,
}

#[cfg(test)]
pub fn build_stats_report(
    pkg: &DocxPackage,
    opts: &StatsOptions,
) -> Result<DocStatsReport, String> {
    build_stats_report_with_filter(pkg, opts, None).map(|(rep, _)| rep)
}

pub fn build_stats_report_with_filter(
    pkg: &DocxPackage,
    opts: &StatsOptions,
    filter: Option<&StatsFilterOptions>,
) -> Result<(DocStatsReport, Option<FilteredStatsReport>), String> {
    build_stats_report_with_filter_predecoded(pkg, opts, filter, None)
}

pub fn build_stats_report_with_filter_predecoded(
    pkg: &DocxPackage,
    opts: &StatsOptions,
    filter: Option<&StatsFilterOptions>,
    predecoded_doc_xml: Option<&str>,
) -> Result<(DocStatsReport, Option<FilteredStatsReport>), String> {
    let mut to_read: Vec<&str> = Vec::with_capacity(4);
    if predecoded_doc_xml.is_none() {
        to_read.push("word/document.xml");
    }
    for secondary in ["word/styles.xml", "word/footnotes.xml", "word/endnotes.xml"] {
        if pkg.has_part(secondary) {
            to_read.push(secondary);
        }
    }
    let batch = if to_read.is_empty() {
        BTreeMap::new()
    } else {
        pkg.read_parts_batch_strings(&to_read)
            .map_err(|e| e.to_string())?
    };
    let doc_xml = match predecoded_doc_xml {
        Some(xml) => xml,
        None => batch
            .get("word/document.xml")
            .map(String::as_str)
            .ok_or_else(|| "missing required OOXML part: word/document.xml".to_string())?,
    };
    let styles_xml = batch.get("word/styles.xml").map(String::as_str);
    let fn_xml = batch.get("word/footnotes.xml").map(String::as_str);
    let en_xml = batch.get("word/endnotes.xml").map(String::as_str);

    if let Some(f) = filter
        && (f.body_only
            || f.exclude_refs
            || f.exclude_captions
            || !f.exclude_sections.is_empty()
            || f.section.is_some())
    {
        let filtered =
            compute_document_stats_filtered(doc_xml, styles_xml, fn_xml, en_xml, opts, f)
                .map_err(|e| e.to_string())?;
        return Ok((filtered.report.clone(), Some(filtered)));
    }

    let rep = compute_document_stats(doc_xml, styles_xml, fn_xml, en_xml, opts)
        .map_err(|e| e.to_string())?;
    Ok((rep, None))
}

pub fn apply_stats_sync_app_xml(
    pkg: &mut DocxPackage,
    stats: &DocStatsReport,
) -> Result<(), String> {
    let app_xml = if pkg.has_part("docProps/app.xml") {
        Some(
            pkg.read_part_string("docProps/app.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let updated = sync_app_xml_stats(app_xml.as_deref(), stats);
    pkg.set_part_string("docProps/app.xml", &updated);
    Ok(())
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn cmd_stats(
    input: &Path,
    output: Option<&Path>,
    view: StatsView,
    by_section: bool,
    exclude_tables: bool,
    include_footnotes: bool,
    sync_app_xml: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    cmd_stats_with_opts(
        input,
        output,
        view,
        by_section,
        exclude_tables,
        include_footnotes,
        None,
        &StatsFilterOptions::default(),
        sync_app_xml,
        commit,
        json_out,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_stats_with_opts(
    input: &Path,
    output: Option<&Path>,
    view: StatsView,
    by_section: bool,
    exclude_tables: bool,
    include_footnotes: bool,
    section: Option<&str>,
    filter: &StatsFilterOptions,
    sync_app_xml: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let opts = StatsOptions {
        view,
        by_section,
        exclude_tables,
        include_footnotes,
    };
    let mut eff_filter = filter.clone();
    eff_filter.view = view;
    if let Some(sec) = section.map(str::trim).filter(|s| !s.is_empty()) {
        eff_filter.section = Some(sec.to_string());
    }
    let (stats, filtered_meta) = build_stats_report_with_filter(&pkg, &opts, Some(&eff_filter))?;

    let dry_run_flag = commit.dry_run;
    let dest = output.unwrap_or(input);
    let (save_rep, dry_run, destination) = if sync_app_xml {
        apply_stats_sync_app_xml(&mut pkg, &stats)?;
        let sr = commit_package(&mut pkg, input, dest, false, commit)?;
        let d = sr.as_ref().map(|r| r.destination.display().to_string());
        (sr, Some(dry_run_flag), d)
    } else {
        (None, None, None)
    };

    let (excluded_paragraphs, excluded_words, excluded_sections_matched, active_section) =
        if let Some(fm) = filtered_meta {
            (
                Some(fm.excluded_paragraphs),
                Some(fm.excluded_words),
                fm.excluded_sections_matched,
                fm.active_section,
            )
        } else {
            (None, None, Vec::new(), None)
        };

    let rep = StatsCliReport {
        stats,
        app_xml_synced: sync_app_xml,
        dry_run,
        destination,
        excluded_paragraphs,
        excluded_words,
        excluded_sections_matched,
        active_section,
    };

    if json_out {
        if sync_app_xml {
            crate::output::emit_write_json(&rep, dest, dry_run_flag, save_rep.as_ref())?;
        } else {
            println!(
                "{}",
                serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
            );
        }
    } else {
        let s = &rep.stats;
        println!(
            "Words: {} (EN={}, CJK={}) | Chars: {} (with spaces: {}) | Reading time: {:.2} min",
            s.total_words_equivalent,
            s.en_words,
            s.cjk_chars,
            s.chars_no_spaces,
            s.chars_with_spaces,
            s.reading_time_minutes
        );
        println!(
            "Structure: {} paragraphs ({} non-empty), {} tables, {} figures, {} equations, {} citations, {} footnotes, {} endnotes",
            s.paragraphs,
            s.non_empty_paragraphs,
            s.tables,
            s.figures,
            s.equations,
            s.citations,
            s.footnotes,
            s.endnotes
        );
        if rep.active_section.is_some()
            || rep.excluded_paragraphs.is_some_and(|n| n > 0)
            || !rep.excluded_sections_matched.is_empty()
        {
            let sec_str = rep
                .active_section
                .as_deref()
                .map(|s| format!("section={}", crate::output::escape_terminal_text(s)))
                .unwrap_or_else(|| "section=(all)".to_string());
            let ex_p = rep.excluded_paragraphs.unwrap_or(0);
            let ex_w = rep.excluded_words.unwrap_or(0);
            let ex_secs = if rep.excluded_sections_matched.is_empty() {
                String::new()
            } else {
                let escaped_secs: Vec<String> = rep
                    .excluded_sections_matched
                    .iter()
                    .map(|s| crate::output::escape_terminal_text(s).into_owned())
                    .collect();
                format!(" [{}]", escaped_secs.join(", "))
            };
            println!("Filter: {sec_str} | Excluded: {ex_p} paragraph(s), {ex_w} word(s){ex_secs}");
        }
        for sec in &s.sections {
            println!(
                "  [H{} | p{}..p{}] {} — words={} (EN={}, CJK={}), tables={}, figures={}",
                sec.level,
                sec.start_p_idx,
                sec.end_p_idx,
                crate::output::escape_terminal_text(&sec.heading),
                sec.total_words_equivalent,
                sec.en_words,
                sec.cjk_chars,
                sec.tables,
                sec.figures
            );
        }
        if rep.app_xml_synced {
            let prefix = if rep.dry_run == Some(true) {
                "[DRY-RUN]"
            } else {
                "[OK]"
            };
            println!(
                "{prefix} Synced docProps/app.xml stats{}",
                rep.destination
                    .as_deref()
                    .map(|d| format!(" -> {}", crate::output::escape_terminal_text(d)))
                    .unwrap_or_default()
            );
        }
    }
    Ok(())
}

pub fn cmd_outline(path: &Path, part: Option<&str>, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let rep = build_outline_report(&pkg, part)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "Outline ({}) — {} section(s), {} paragraph(s), {} table(s), {} figure(s):",
            crate::output::escape_terminal_text(&rep.part),
            rep.section_count,
            rep.total_paragraphs,
            rep.total_tables,
            rep.total_figures
        );
        for h in &rep.headings {
            let indent = "  ".repeat(usize::from(h.level.saturating_sub(1)));
            let style = h
                .style
                .as_deref()
                .map(|s| crate::output::escape_terminal_text(s).into_owned())
                .unwrap_or_else(|| "-".to_string());
            let pid = h
                .para_id
                .as_deref()
                .map(|id| format!(" paraId={}", crate::output::escape_terminal_text(id)))
                .unwrap_or_default();
            println!(
                "{indent}[H{} p{}..p{} ({style}{pid})] {} (paras={}, tbl={}, fig={})",
                h.level,
                h.p_idx,
                h.end_p_idx,
                crate::output::escape_terminal_text(&h.text),
                h.para_count,
                h.table_count,
                h.figure_count
            );
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct ReadSliceOptions<'a> {
    pub para: Option<&'a str>,
    pub range: Option<&'a str>,
    pub section: Option<&'a str>,
    pub inline_tables: bool,
    pub include_notes: bool,
    pub include_comments: bool,
}

/// Parses `--para` specifications for `wordx read` (`p10`, `p10,p14`, `p20-p22`, `p20..p22`,
/// `id:<paraId>`, `bm:<bookmark>`, or comma-separated combinations) and returns sorted,
/// deduplicated paragraph indices in document order.
pub fn parse_para_scope(raw: &str, idx: &DocumentIndex) -> Result<Vec<usize>, String> {
    let clean = raw.trim();
    if clean.is_empty() {
        return Err(
            "invalid --para '' (expected pN, pA,pB, pA-pB, pA..pB, id:HEX, or bm:NAME)".to_string(),
        );
    }

    let mut indices = BTreeSet::new();
    for part in clean.split(',') {
        let tok = part.trim();
        if tok.is_empty() {
            return Err(format!("invalid empty selector in --para '{raw}'"));
        }
        if tok.starts_with("id:") || tok.starts_with("bm:") {
            let sel = ParaSelector::from_args(Some(tok), None).map_err(|e| e.to_string())?;
            let p = resolve_paragraph(idx, &sel).map_err(|e| e.to_string())?;
            indices.insert(p.index);
        } else if tok.contains("..") || tok.contains('-') {
            let (s, e) = parse_range(Some(tok), idx.paragraphs.len())?;
            if s >= e {
                return Err(format!(
                    "paragraph range '{tok}' out of range (0..{})",
                    idx.paragraphs.len()
                ));
            }
            for i in s..e {
                indices.insert(i);
            }
        } else {
            let normalized = if tok.starts_with('P') && tok.len() > 1 {
                format!("p{}", &tok[1..])
            } else {
                tok.to_string()
            };
            let sel =
                ParaSelector::from_args(Some(&normalized), None).map_err(|e| e.to_string())?;
            let p = resolve_paragraph(idx, &sel).map_err(|e| e.to_string())?;
            indices.insert(p.index);
        }
    }

    Ok(indices.into_iter().collect())
}

fn resolve_read_para_bounds(
    pkg: &DocxPackage,
    doc_xml: &str,
    idx: &DocumentIndex,
    range: Option<&str>,
    section: Option<&str>,
) -> Result<(usize, usize), String> {
    let sec_query = section.map(str::trim).filter(|s| !s.is_empty());
    let Some(sec) = sec_query else {
        return parse_range(range, idx.paragraphs.len());
    };

    let styles_xml = if pkg.has_part("word/styles.xml") {
        Some(
            pkg.read_part_string("word/styles.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let (s_start, s_end_inc, span) =
        resolve_section_para_range(doc_xml, styles_xml.as_deref(), idx, sec)
            .map_err(|e| e.to_string())?;
    let s_end = if idx.paragraphs.is_empty() {
        0
    } else {
        (s_end_inc + 1).min(idx.paragraphs.len())
    };
    if let Some(r) = range {
        let (r_start, r_end) = parse_range(Some(r), idx.paragraphs.len())?;
        let st = r_start.max(s_start);
        let en = r_end.min(s_end);
        if st >= en {
            return Err(format!(
                "range '{r}' conflicts with section '{}' (p{}..p{})",
                span.title, span.start_para_idx, span.end_para_idx_inclusive
            ));
        }
        Ok((st, en))
    } else {
        Ok((s_start.min(idx.paragraphs.len()), s_end))
    }
}

fn collect_read_annotations(
    pkg: &DocxPackage,
    doc_xml: &str,
    include_notes: bool,
    include_comments: bool,
) -> Result<(HashMap<usize, Vec<String>>, HashMap<usize, Vec<String>>), String> {
    let mut notes_by_para: HashMap<usize, Vec<String>> = HashMap::new();
    let mut comments_by_para: HashMap<usize, Vec<String>> = HashMap::new();
    if !include_notes && !include_comments {
        return Ok((notes_by_para, comments_by_para));
    }

    let mut wanted: Vec<&str> = Vec::new();
    if include_notes {
        if pkg.has_part("word/footnotes.xml") {
            wanted.push("word/footnotes.xml");
        }
        if pkg.has_part("word/endnotes.xml") {
            wanted.push("word/endnotes.xml");
        }
    }
    if include_comments && pkg.has_part("word/comments.xml") {
        wanted.push("word/comments.xml");
        if pkg.has_part("word/commentsExtended.xml") {
            wanted.push("word/commentsExtended.xml");
        }
    }
    if wanted.is_empty() {
        return Ok((notes_by_para, comments_by_para));
    }
    let batch = pkg
        .read_parts_batch_strings(&wanted)
        .map_err(|e| e.to_string())?;

    if include_notes {
        if let Some(fn_xml) = batch.get("word/footnotes.xml") {
            for item in
                list_notes(fn_xml, doc_xml, NoteKind::Footnote).map_err(|e| e.to_string())?
            {
                if let Some(pi) = item.para_idx {
                    notes_by_para.entry(pi).or_default().push(format!(
                        "[fn{}] {}",
                        item.id,
                        item.text.trim()
                    ));
                }
            }
        }
        if let Some(en_xml) = batch.get("word/endnotes.xml") {
            for item in list_notes(en_xml, doc_xml, NoteKind::Endnote).map_err(|e| e.to_string())? {
                if let Some(pi) = item.para_idx {
                    notes_by_para.entry(pi).or_default().push(format!(
                        "[en{}] {}",
                        item.id,
                        item.text.trim()
                    ));
                }
            }
        }
    }

    if include_comments && let Some(c_xml) = batch.get("word/comments.xml") {
        let cext = batch.get("word/commentsExtended.xml").map(String::as_str);
        for c in parse_comments_full(c_xml, doc_xml, cext).map_err(|e| e.to_string())? {
            if let Some(pi) = c.para_idx {
                let status = if c.resolved { " (resolved)" } else { "" };
                comments_by_para.entry(pi).or_default().push(format!(
                    "[c{} @{}{status}] {}",
                    c.id,
                    c.author,
                    c.text.trim()
                ));
            }
        }
    }

    Ok((notes_by_para, comments_by_para))
}

#[allow(clippy::too_many_arguments)]
enum ReadSlotKind<'a> {
    Single(&'a ParagraphSpan),
    TableRow(Vec<&'a ParagraphSpan>),
}

struct ReadSlot<'a> {
    part_idx: usize,
    para_index: usize,
    kind: ReadSlotKind<'a>,
}

fn build_read_slots<'a>(
    part_idx: usize,
    selected_paras: &[&'a ParagraphSpan],
    inline_tables: bool,
) -> Vec<ReadSlot<'a>> {
    let mut slots = Vec::new();
    let mut i = 0usize;
    while i < selected_paras.len() {
        let p = selected_paras[i];
        if inline_tables
            && p.in_table
            && let (Some(t_idx), Some(r_idx)) = (p.table_idx, p.row_idx)
        {
            let group_start = i;
            let mut j = i + 1;
            while j < selected_paras.len() {
                let q = selected_paras[j];
                if q.in_table && q.table_idx == Some(t_idx) && q.row_idx == Some(r_idx) {
                    j += 1;
                } else {
                    break;
                }
            }
            slots.push(ReadSlot {
                part_idx,
                para_index: p.index,
                kind: ReadSlotKind::TableRow(selected_paras[group_start..j].to_vec()),
            });
            i = j;
        } else {
            slots.push(ReadSlot {
                part_idx,
                para_index: p.index,
                kind: ReadSlotKind::Single(p),
            });
            i += 1;
        }
    }
    slots
}

fn render_read_slot(
    slot: &ReadSlot<'_>,
    part_name: Option<String>,
    doc_xml: &str,
    view: ReadView,
    notes_by_para: &HashMap<usize, Vec<String>>,
    comments_by_para: &HashMap<usize, Vec<String>>,
) -> ParaView {
    match &slot.kind {
        ReadSlotKind::TableRow(row_paras) => {
            let p = row_paras[0];
            let mut cells: Vec<(Option<usize>, Vec<String>)> = Vec::new();
            let mut row_notes = Vec::new();
            let mut row_comments = Vec::new();
            let mut row_has_comments = false;

            for rp in row_paras {
                row_has_comments |= rp.has_comments;
                if let Some(ns) = notes_by_para.get(&rp.index) {
                    row_notes.extend(ns.iter().cloned());
                }
                if let Some(cs) = comments_by_para.get(&rp.index) {
                    row_comments.extend(cs.iter().cloned());
                }
                let rendered = render_paragraph_compact(rp.span.slice(doc_xml), view);
                if let Some(last) = cells.last_mut()
                    && last.0 == rp.col_idx
                {
                    if !rendered.trim().is_empty() {
                        last.1.push(rendered);
                    }
                } else {
                    let mut v = Vec::new();
                    if !rendered.trim().is_empty() {
                        v.push(rendered);
                    }
                    cells.push((rp.col_idx, v));
                }
            }
            let cell_strs: Vec<String> = cells
                .into_iter()
                .map(|(_, parts)| parts.join(" / "))
                .collect();
            ParaView {
                part: part_name,
                index: p.index,
                para_id: p.para_id.clone(),
                style: None,
                in_table: true,
                table_idx: p.table_idx,
                row_idx: p.row_idx,
                col_idx: None,
                has_comments: row_has_comments,
                text: format!("| {} |", cell_strs.join(" | ")),
                notes: row_notes,
                comments: row_comments,
            }
        }
        ReadSlotKind::Single(p) => ParaView {
            part: part_name,
            index: p.index,
            para_id: p.para_id.clone(),
            style: p.style.clone(),
            in_table: p.in_table,
            table_idx: p.table_idx,
            row_idx: p.row_idx,
            col_idx: p.col_idx,
            has_comments: p.has_comments,
            text: render_paragraph_compact(p.span.slice(doc_xml), view),
            notes: notes_by_para.get(&p.index).cloned().unwrap_or_default(),
            comments: comments_by_para.get(&p.index).cloned().unwrap_or_default(),
        },
    }
}

struct PartReadContext<'a> {
    part_name: Option<String>,
    xml: &'a str,
    include_notes: bool,
    include_comments: bool,
    annotations: Option<(HashMap<usize, Vec<String>>, HashMap<usize, Vec<String>>)>,
}

#[allow(clippy::too_many_arguments)]
fn paginate_read_slots(
    pkg: &DocxPackage,
    parts: &mut [PartReadContext<'_>],
    slots: &[ReadSlot<'_>],
    view: ReadView,
    start_p: usize,
    end_p: usize,
    is_discrete: bool,
    limit: Option<usize>,
    offset: Option<usize>,
    max_chars: Option<usize>,
    max_json_bytes: Option<usize>,
) -> Result<PaginatedResult<ParaView>, String> {
    let paginated =
        limit.is_some() || offset.is_some() || max_chars.is_some() || max_json_bytes.is_some();
    let eff_offset = offset.unwrap_or(0);
    let eff_limit = limit.unwrap_or(usize::MAX);
    let eff_max_chars = max_chars.unwrap_or(usize::MAX);
    let eff_max_json_bytes = max_json_bytes.unwrap_or(usize::MAX);
    let reported_max_bytes = max_json_bytes.or(max_chars).unwrap_or(0);

    let logical_total = slots.len();
    let mut out_items = Vec::new();
    let mut chars_used = 0usize;
    let mut bytes_used = 0usize;
    let mut has_more = false;

    if !paginated || eff_limit > 0 {
        for slot in slots.iter().skip(eff_offset) {
            if paginated && out_items.len() >= eff_limit {
                has_more = true;
                break;
            }
            let pctx = &mut parts[slot.part_idx];
            if pctx.annotations.is_none() {
                pctx.annotations = Some(collect_read_annotations(
                    pkg,
                    pctx.xml,
                    pctx.include_notes,
                    pctx.include_comments,
                )?);
            }
            let (notes_by_para, comments_by_para) = pctx
                .annotations
                .as_ref()
                .ok_or_else(|| "missing annotations cache".to_string())?;
            let item = render_read_slot(
                slot,
                pctx.part_name.clone(),
                pctx.xml,
                view,
                notes_by_para,
                comments_by_para,
            );
            let item_chars = item.text.chars().count();
            let item_bytes = if max_json_bytes.is_some() {
                serde_json::to_string(&item)
                    .map(|s| s.len() + 1)
                    .unwrap_or(0)
            } else {
                0
            };
            if paginated
                && !out_items.is_empty()
                && (chars_used + item_chars > eff_max_chars
                    || bytes_used + item_bytes > eff_max_json_bytes)
            {
                has_more = true;
                break;
            }
            chars_used += item_chars;
            bytes_used += item_bytes;
            out_items.push(item);
        }
    }
    if paginated && !has_more && eff_offset + out_items.len() < logical_total {
        has_more = true;
    }
    let next_offset = if has_more {
        Some(eff_offset + out_items.len())
    } else {
        None
    };
    let next_range = if is_discrete {
        None
    } else {
        next_offset.and_then(|no| {
            let next_p = slots.get(no).map(|s| s.para_index)?;
            let abs_last = end_p.saturating_sub(1);
            if next_p <= abs_last && next_p >= start_p {
                Some(format!("p{next_p}..p{abs_last}"))
            } else {
                None
            }
        })
    };
    Ok(PaginatedResult {
        total: logical_total,
        returned: out_items.len(),
        offset: eff_offset,
        limit: limit.unwrap_or(logical_total),
        max_bytes: reported_max_bytes,
        truncated: has_more,
        has_more,
        next_offset,
        next_range,
        items: out_items,
    })
}

fn select_para_spans_single_part<'a>(
    pkg: &DocxPackage,
    doc_xml: &str,
    styles_xml: Option<&str>,
    idx: &'a DocumentIndex,
    slice_opts: &ReadSliceOptions<'_>,
    scope: &ScopeQuery,
) -> Result<(Vec<&'a ParagraphSpan>, usize, usize, bool), String> {
    let mut eff_scope = scope.clone();
    if let Some(p) = slice_opts.para {
        eff_scope.paras.push(p.to_string());
    }
    if let Some(sec) = slice_opts.section.map(str::trim).filter(|s| !s.is_empty())
        && eff_scope.section.is_none()
    {
        eff_scope.section = Some(sec.to_string());
    }

    if eff_scope.paras.is_empty()
        && eff_scope.style.is_none()
        && eff_scope.contains.is_none()
        && !eff_scope.body_only
        && !eff_scope.headings_only
        && !eff_scope.tables_only
    {
        if let Some(para_spec) = slice_opts.para {
            if slice_opts.range.is_some() || slice_opts.section.is_some() {
                return Err("cannot combine --para with --range or --section".to_string());
            }
            let selected_indices = parse_para_scope(para_spec, idx)?;
            let sp = selected_indices.first().copied().unwrap_or(0);
            let ep = selected_indices
                .last()
                .map(|last| last.saturating_add(1))
                .unwrap_or(0);
            let paras = selected_indices
                .into_iter()
                .map(|i| &idx.paragraphs[i])
                .collect();
            return Ok((paras, sp, ep, true));
        }
        let (sp, ep) = resolve_read_para_bounds(
            pkg,
            doc_xml,
            idx,
            slice_opts.range,
            eff_scope.section.as_deref(),
        )?;
        let paras = if sp < ep {
            idx.paragraphs[sp..ep].iter().collect()
        } else {
            Vec::new()
        };
        return Ok((paras, sp, ep, false));
    }

    let mut selected_indices = eff_scope
        .resolve(doc_xml, styles_xml, idx)
        .map_err(|e| e.to_string())?;
    if let Some(r) = slice_opts.range {
        let (rs, re_excl) = parse_range(Some(r), idx.paragraphs.len())?;
        selected_indices.retain(|&i| i >= rs && i < re_excl);
    }
    let sp = selected_indices.first().copied().unwrap_or(0);
    let ep = selected_indices
        .last()
        .map(|last| last.saturating_add(1))
        .unwrap_or(0);
    let paras: Vec<&ParagraphSpan> = selected_indices
        .into_iter()
        .map(|i| &idx.paragraphs[i])
        .collect();
    Ok((paras, sp, ep, true))
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn build_read_page(
    pkg: &DocxPackage,
    doc_xml: &str,
    idx: &DocumentIndex,
    view: ReadView,
    slice_opts: &ReadSliceOptions<'_>,
    limit: Option<usize>,
    offset: Option<usize>,
    max_chars: Option<usize>,
    max_json_bytes: Option<usize>,
) -> Result<(PaginatedResult<ParaView>, usize, usize), String> {
    build_read_page_with_scope(
        pkg,
        doc_xml,
        idx,
        view,
        slice_opts,
        &ScopeQuery::default(),
        limit,
        offset,
        max_chars,
        max_json_bytes,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_read_page_with_scope(
    pkg: &DocxPackage,
    doc_xml: &str,
    idx: &DocumentIndex,
    view: ReadView,
    slice_opts: &ReadSliceOptions<'_>,
    scope: &ScopeQuery,
    limit: Option<usize>,
    offset: Option<usize>,
    max_chars: Option<usize>,
    max_json_bytes: Option<usize>,
) -> Result<(PaginatedResult<ParaView>, usize, usize), String> {
    let styles_xml = if pkg.has_part("word/styles.xml") {
        Some(
            pkg.read_part_string("word/styles.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let (selected_paras, start_p, end_p, is_discrete) =
        select_para_spans_single_part(pkg, doc_xml, styles_xml.as_deref(), idx, slice_opts, scope)?;
    let slots = build_read_slots(0, &selected_paras, slice_opts.inline_tables);
    let mut parts = [PartReadContext {
        part_name: None,
        xml: doc_xml,
        include_notes: slice_opts.include_notes,
        include_comments: slice_opts.include_comments,
        annotations: None,
    }];
    let page = paginate_read_slots(
        pkg,
        &mut parts,
        &slots,
        view,
        start_p,
        end_p,
        is_discrete,
        limit,
        offset,
        max_chars,
        max_json_bytes,
    )?;
    Ok((page, start_p, end_p))
}

fn is_selector_miss_error(err: &str) -> bool {
    err.contains("not found")
        || err.contains("no paragraph found")
        || err.contains("no bookmark found")
        || err.contains("no heading matching")
        || err.contains("out of range")
}

fn split_para_selector_tokens(
    slice_para: Option<&str>,
    scope_paras: &[String],
) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    for raw in scope_paras.iter().map(String::as_str).chain(slice_para) {
        let clean = raw.trim();
        if clean.is_empty() {
            return Err(
                "invalid --para '' (expected pN, pA,pB, pA-pB, pA..pB, id:HEX, or bm:NAME)"
                    .to_string(),
            );
        }
        for part in clean.split(',') {
            let tok = part.trim();
            if tok.is_empty() {
                return Err(format!("invalid empty selector in --para '{raw}'"));
            }
            tokens.push(tok.to_string());
        }
    }
    Ok(tokens)
}

fn resolve_all_parts_para_indices(
    part_xml: &str,
    styles_xml: Option<&str>,
    p_idx: &DocumentIndex,
    para_tokens: &[String],
    base_scope: &ScopeQuery,
) -> Result<(Vec<usize>, Option<String>), String> {
    if para_tokens.is_empty() {
        let mut s = base_scope.clone();
        s.paras.clear();
        return match s.resolve(part_xml, styles_xml, p_idx) {
            Ok(indices) => Ok((indices, None)),
            Err(e) => {
                let msg = e.to_string();
                if is_selector_miss_error(&msg) {
                    Ok((Vec::new(), Some(msg)))
                } else {
                    Err(msg)
                }
            }
        };
    }

    let mut matched = BTreeSet::new();
    let mut first_miss: Option<String> = None;
    for tok in para_tokens {
        let mut tok_scope = base_scope.clone();
        tok_scope.paras = vec![tok.clone()];
        match tok_scope.resolve(part_xml, styles_xml, p_idx) {
            Ok(indices) => {
                matched.extend(indices);
            }
            Err(e) => {
                let msg = e.to_string();
                if is_selector_miss_error(&msg) {
                    if first_miss.is_none() {
                        first_miss = Some(msg);
                    }
                } else {
                    return Err(msg);
                }
            }
        }
    }
    Ok((matched.into_iter().collect(), first_miss))
}

/// Reads and paginates all OOXML story parts (`body`, `header*`, `footer*`,
/// `footnotes`, `endnotes`, `comments`) in deterministic document order for `--part all`.
#[allow(clippy::too_many_arguments)]
pub fn build_read_all_parts_page(
    pkg: &DocxPackage,
    view: ReadView,
    slice_opts: &ReadSliceOptions<'_>,
    scope: &ScopeQuery,
    limit: Option<usize>,
    offset: Option<usize>,
    max_chars: Option<usize>,
    max_json_bytes: Option<usize>,
) -> Result<PaginatedResult<ParaView>, String> {
    if slice_opts.range.is_some() {
        let _ = parse_range(slice_opts.range, usize::MAX)?;
    }
    let para_tokens = split_para_selector_tokens(slice_opts.para, &scope.paras)?;
    let mut base_scope = scope.clone();
    if let Some(sec) = slice_opts.section.map(str::trim).filter(|s| !s.is_empty())
        && base_scope.section.is_none()
    {
        base_scope.section = Some(sec.to_string());
    }
    let has_explicit_selector = !para_tokens.is_empty()
        || base_scope
            .section
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());

    let parts = collect_searchable_parts(pkg);
    let mut batch_refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    if pkg.has_part("word/styles.xml") {
        batch_refs.push("word/styles.xml");
    }
    let loaded = pkg
        .read_parts_batch_strings(&batch_refs)
        .map_err(|e| e.to_string())?;
    let styles_xml = loaded.get("word/styles.xml").map(String::as_str);

    let mut part_indices: Vec<(String, DocumentIndex)> = Vec::new();
    for part_name in &parts {
        let Some(part_xml) = loaded.get(part_name) else {
            continue;
        };
        let p_idx = DocumentIndex::parse(part_xml).map_err(|e| e.to_string())?;
        part_indices.push((part_name.clone(), p_idx));
    }

    let mut part_contexts: Vec<PartReadContext<'_>> = Vec::with_capacity(part_indices.len());
    let mut all_slots: Vec<ReadSlot<'_>> = Vec::new();
    let mut matched_any_selector = false;
    let mut first_selector_err: Option<String> = None;

    for (part_name, p_idx) in &part_indices {
        let Some(part_xml) = loaded.get(part_name) else {
            continue;
        };
        let is_body = part_name == "word/document.xml";
        let (indices, miss_err) =
            resolve_all_parts_para_indices(part_xml, styles_xml, p_idx, &para_tokens, &base_scope)?;
        if let Some(err) = miss_err
            && first_selector_err.is_none()
        {
            first_selector_err = Some(err);
        }
        if !indices.is_empty() {
            matched_any_selector = true;
        }
        let part_slot_idx = part_contexts.len();
        part_contexts.push(PartReadContext {
            part_name: Some(part_name.clone()),
            xml: part_xml.as_str(),
            include_notes: slice_opts.include_notes && is_body,
            include_comments: slice_opts.include_comments && is_body,
            annotations: None,
        });
        let selected_paras: Vec<&ParagraphSpan> =
            indices.into_iter().map(|i| &p_idx.paragraphs[i]).collect();
        all_slots.extend(build_read_slots(
            part_slot_idx,
            &selected_paras,
            slice_opts.inline_tables,
        ));
    }

    if has_explicit_selector
        && !matched_any_selector
        && let Some(err) = first_selector_err
    {
        return Err(err);
    }

    let ranged_slots = if let Some(r) = slice_opts.range {
        let (rs, re_excl) = parse_range(Some(r), all_slots.len())?;
        &all_slots[rs..re_excl]
    } else {
        all_slots.as_slice()
    };

    paginate_read_slots(
        pkg,
        &mut part_contexts,
        ranged_slots,
        view,
        0,
        0,
        true,
        limit,
        offset,
        max_chars,
        max_json_bytes,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn cmd_read_with_opts(
    path: &Path,
    slice_opts: &ReadSliceOptions<'_>,
    part: Option<&str>,
    format: ReadFormat,
    view: ReadView,
    limit: Option<usize>,
    offset: Option<usize>,
    max_chars: Option<usize>,
) -> Result<(), String> {
    cmd_read_with_scope(
        path,
        slice_opts,
        &ScopeQuery::default(),
        part,
        format,
        view,
        limit,
        offset,
        max_chars,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_read_with_scope(
    path: &Path,
    slice_opts: &ReadSliceOptions<'_>,
    scope: &ScopeQuery,
    part: Option<&str>,
    format: ReadFormat,
    view: ReadView,
    limit: Option<usize>,
    offset: Option<usize>,
    max_chars: Option<usize>,
) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let all_parts = part
        .map(str::trim)
        .is_some_and(|p| p.eq_ignore_ascii_case("all"));
    let paginated = limit.is_some() || offset.is_some() || max_chars.is_some();

    let resp = if all_parts {
        build_read_all_parts_page(
            &pkg, view, slice_opts, scope, limit, offset, max_chars, None,
        )?
    } else {
        let part_path = resolve_part_path(part);
        let doc_xml = pkg
            .read_part_string(&part_path)
            .map_err(|e| e.to_string())?;
        let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
        let (page, _, _) = build_read_page_with_scope(
            &pkg, &doc_xml, &idx, view, slice_opts, scope, limit, offset, max_chars, None,
        )?;
        page
    };
    let has_explicit_para = slice_opts.para.is_some() || !scope.paras.is_empty();

    match format {
        ReadFormat::Json => {
            if paginated {
                let json = serde_json::to_string_pretty(&resp).map_err(|e| e.to_string())?;
                crate::output::write_stdout_line(&json)
                    .map_err(|e| format!("stdout write error: {e}"))?;
            } else {
                let json = serde_json::to_string_pretty(&resp.items).map_err(|e| e.to_string())?;
                crate::output::write_stdout_line(&json)
                    .map_err(|e| format!("stdout write error: {e}"))?;
            }
        }
        ReadFormat::Md => {
            let mut current_part: Option<&str> = None;
            for item in &resp.items {
                if !has_explicit_para
                    && item.text.trim().is_empty()
                    && item.notes.is_empty()
                    && item.comments.is_empty()
                {
                    continue;
                }
                if all_parts
                    && let Some(p_name) = item.part.as_deref()
                    && current_part != Some(p_name)
                {
                    if current_part.is_some()
                        && !crate::output::write_stdout_line("")
                            .map_err(|e| format!("stdout write error: {e}"))?
                    {
                        return Ok(());
                    }
                    if !crate::output::write_stdout_line(&format!(
                        "## [{}]",
                        crate::output::escape_terminal_text(p_name)
                    ))
                    .map_err(|e| format!("stdout write error: {e}"))?
                    {
                        return Ok(());
                    }
                    current_part = Some(p_name);
                }
                let safe_text = crate::output::escape_terminal_multiline(&item.text);
                let line = if slice_opts.inline_tables && item.in_table && item.col_idx.is_none() {
                    let t_idx = item.table_idx.unwrap_or(0);
                    let r_idx = item.row_idx.unwrap_or(0);
                    format!("[p{} [tbl{}:r{}]] {}", item.index, t_idx, r_idx, safe_text)
                } else {
                    let style_tag = item
                        .style
                        .as_deref()
                        .map(|s| format!(" ({})", crate::output::escape_terminal_text(s)))
                        .unwrap_or_default();
                    let tbl_tag = if item.in_table { " [tbl]" } else { "" };
                    format!("[p{}{}{}] {}", item.index, style_tag, tbl_tag, safe_text)
                };
                if !crate::output::write_stdout_line(&line)
                    .map_err(|e| format!("stdout write error: {e}"))?
                {
                    return Ok(());
                }
                for n in &item.notes {
                    if !crate::output::write_stdout_line(&format!(
                        "  {}",
                        crate::output::escape_terminal_multiline(n)
                    ))
                    .map_err(|e| format!("stdout write error: {e}"))?
                    {
                        return Ok(());
                    }
                }
                for c in &item.comments {
                    if !crate::output::write_stdout_line(&format!(
                        "  {}",
                        crate::output::escape_terminal_multiline(c)
                    ))
                    .map_err(|e| format!("stdout write error: {e}"))?
                    {
                        return Ok(());
                    }
                }
            }
            if resp.has_more {
                let line = format!(
                    "... truncated ({} of {} shown; next --offset {})",
                    resp.returned,
                    resp.total,
                    resp.offset + resp.returned
                );
                crate::output::write_stdout_line(&line)
                    .map_err(|e| format!("stdout write error: {e}"))?;
            }
        }
    }
    Ok(())
}

pub fn parse_range(range: Option<&str>, total: usize) -> Result<(usize, usize), String> {
    let Some(r) = range else {
        return Ok((0, total));
    };
    let clean = r.trim();
    if clean.is_empty() {
        return Err("invalid range '' (expected p0..p10 or p0-p10)".to_string());
    }
    let parse_idx = |raw: &str| -> Result<usize, String> {
        let t = raw.trim();
        let num = t
            .strip_prefix('p')
            .or_else(|| t.strip_prefix('P'))
            .unwrap_or(t);
        num.parse::<usize>()
            .map_err(|_| format!("invalid range '{clean}' (expected p0..p10 or p0-p10)"))
    };
    if let Some((a, b)) = clean.split_once("..") {
        if a.trim().is_empty() && b.trim().is_empty() {
            return Err(format!(
                "invalid range '{clean}' (expected p0..p10 or p0-p10)"
            ));
        }
        let start = if a.trim().is_empty() {
            0
        } else {
            parse_idx(a)?
        };
        let end = if b.trim().is_empty() {
            total
        } else {
            let end_incl = parse_idx(b)?;
            if end_incl < start {
                return Err(format!(
                    "invalid range '{clean}' (start {start} > end {end_incl}; expected p0..p10 or p0-p10)"
                ));
            }
            end_incl.saturating_add(1)
        };
        Ok((start.min(total), end.min(total)))
    } else if let Some((a, b)) = clean.split_once('-') {
        if a.trim().is_empty() || b.trim().is_empty() {
            return Err(format!(
                "invalid range '{clean}' (expected p0..p10 or p0-p10)"
            ));
        }
        let start = parse_idx(a)?;
        let end_incl = parse_idx(b)?;
        if end_incl < start {
            return Err(format!(
                "invalid range '{clean}' (start {start} > end {end_incl}; expected p0..p10 or p0-p10)"
            ));
        }
        Ok((start.min(total), end_incl.saturating_add(1).min(total)))
    } else {
        let single = parse_idx(clean)?;
        let start = single.min(total);
        Ok((start, single.saturating_add(1).min(total)))
    }
}

#[derive(Clone, Copy)]
enum MarkupTarget {
    Out,
    FieldDisp,
    SimpleField(usize),
    Suppressed,
}

struct CompactParaCursor {
    view: ReadView,
    ins_depth: usize,
    del_depth: usize,
    move_from_depth: usize,
    move_to_depth: usize,
    ppr_depth: usize,
    run_depth: usize,
    rpr_depth: usize,
    field_depth: usize,
    field_after_sep: bool,
    run_fld_begin: bool,
    run_fld_sep: bool,
    run_fld_end: bool,
    out: String,
    field_disp: String,
    simple_fields: Vec<(String, String, bool)>,
    markup_stack: Vec<MarkupTarget>,
}

fn format_compact_field_marker(field_instr: &str, field_disp: &str) -> String {
    match classify_instr(field_instr) {
        CitationKind::ZoteroItem => {
            let (_, keys) = extract_zotero_metadata(field_instr);
            if keys.is_empty() {
                format!("[@zot|{}]", field_disp.trim())
            } else {
                format!("[@zot:{}|{}]", keys.join(","), field_disp.trim())
            }
        }
        CitationKind::ZoteroBibl => "[@zot:BIBLIOGRAPHY]".to_string(),
        CitationKind::EndNoteCite => format!("[@en|{}]", field_disp.trim()),
        CitationKind::EndNoteReflist => "[@en:BIBLIOGRAPHY]".to_string(),
        CitationKind::MendeleyLegacy | CitationKind::MendeleySdt => {
            format!("[@mendeley|{}]", field_disp.trim())
        }
        CitationKind::NoteExpressRef => format!("[@ne|{}]", field_disp.trim()),
        CitationKind::NoteExpressBib => "[@ne:BIBLIOGRAPHY]".to_string(),
        CitationKind::WordBuiltIn => format!("[@cite|{}]", field_disp.trim()),
        CitationKind::OtherField => field_disp.to_string(),
    }
}

impl CompactParaCursor {
    fn is_visible(&self) -> bool {
        match self.view {
            ReadView::Final => self.del_depth == 0 && self.move_from_depth == 0,
            ReadView::Original => self.ins_depth == 0 && self.move_to_depth == 0,
            ReadView::Markup => true,
        }
    }

    #[inline]
    fn push_visible_str(&mut self, s: &str) {
        if !self.is_visible() {
            return;
        }
        self.push_field_or_out(s);
    }

    #[inline]
    fn push_field_or_out(&mut self, s: &str) {
        if self.field_depth > 0 && self.field_after_sep {
            self.field_disp.push_str(s);
        } else if self.field_depth == 0 {
            if let Some((_, disp, _)) = self.simple_fields.last_mut() {
                disp.push_str(s);
            } else {
                self.out.push_str(s);
            }
        }
    }

    #[inline]
    fn push_visible_char(&mut self, ch: char) {
        if !self.is_visible() {
            return;
        }
        if self.field_depth > 0 && self.field_after_sep {
            self.field_disp.push(ch);
        } else if self.field_depth == 0 {
            if let Some((_, disp, _)) = self.simple_fields.last_mut() {
                disp.push(ch);
            } else {
                self.out.push(ch);
            }
        }
    }

    fn push_markup_open(&mut self, tok: &str) {
        if self.view != ReadView::Markup {
            self.markup_stack.push(MarkupTarget::Suppressed);
            return;
        }
        if self.field_depth > 0 {
            if self.field_after_sep {
                self.field_disp.push_str(tok);
                self.markup_stack.push(MarkupTarget::FieldDisp);
            } else {
                self.markup_stack.push(MarkupTarget::Suppressed);
            }
        } else if !self.simple_fields.is_empty() {
            let idx = self.simple_fields.len() - 1;
            self.simple_fields[idx].1.push_str(tok);
            self.markup_stack.push(MarkupTarget::SimpleField(idx));
        } else {
            self.out.push_str(tok);
            self.markup_stack.push(MarkupTarget::Out);
        }
    }

    fn push_markup_close(&mut self, tok: &str) {
        let Some(target) = self.markup_stack.pop() else {
            return;
        };
        if self.view != ReadView::Markup {
            return;
        }
        match target {
            MarkupTarget::Out => self.out.push_str(tok),
            MarkupTarget::FieldDisp => self.field_disp.push_str(tok),
            MarkupTarget::SimpleField(idx) => {
                if let Some((_, disp, _)) = self.simple_fields.get_mut(idx) {
                    disp.push_str(tok);
                } else {
                    self.out.push_str(tok);
                }
            }
            MarkupTarget::Suppressed => {}
        }
    }

    fn handle_inline_elem(&mut self, e: &BytesStart<'_>) {
        match e.name().as_ref() {
            "w:tab" => {
                if self.ppr_depth == 0 && self.run_depth > 0 && self.rpr_depth == 0 {
                    self.push_visible_char('\t');
                }
            }
            "w:br" | "w:cr" => self.push_visible_char(' '),
            "w:noBreakHyphen" => self.push_visible_char('\u{2011}'),
            "w:softHyphen" => {}
            "w:sym" => {
                if let Some(ch) = decode_w_sym_elem(e) {
                    self.push_visible_char(ch);
                }
            }
            "w:fldChar" => {
                for a in e.attributes().flatten() {
                    if a.key.as_ref() == "w:fldCharType" {
                        let val = decode_attr_lossy(&a);
                        match val.as_str() {
                            "begin" => self.run_fld_begin = true,
                            "separate" => self.run_fld_sep = true,
                            "end" => self.run_fld_end = true,
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

pub fn render_paragraph_compact(para_xml: &str, view: ReadView) -> String {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut cur = CompactParaCursor {
        view,
        ins_depth: 0,
        del_depth: 0,
        move_from_depth: 0,
        move_to_depth: 0,
        ppr_depth: 0,
        run_depth: 0,
        rpr_depth: 0,
        field_depth: 0,
        field_after_sep: false,
        run_fld_begin: false,
        run_fld_sep: false,
        run_fld_end: false,
        out: String::new(),
        field_disp: String::new(),
        simple_fields: Vec::new(),
        markup_stack: Vec::new(),
    };
    let mut fallback_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut drawing_depth = 0usize;
    let mut in_wt = false;
    let mut in_del_text = false;
    let mut in_instr = false;
    let mut in_del_instr = false;

    let mut math_depth = 0usize;
    let mut math_start = 0usize;
    let mut math_is_display = false;
    let mut field_instr = String::new();
    let mut field_begin_del_depth = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let event = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(ev) => ev,
        };
        let ev_end = reader.buffer_position() as usize;

        match event {
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:drawing" {
                    drawing_depth += 1;
                    continue;
                }
                if drawing_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:txbxContent" {
                    txbx_depth += 1;
                    continue;
                }
                if txbx_depth > 0 {
                    continue;
                }
                if math_depth > 0 {
                    if matches!(qn.as_ref(), "m:oMath" | "m:oMathPara") {
                        math_depth += 1;
                    }
                    continue;
                }
                match qn.as_ref() {
                    "m:oMathPara" => {
                        math_depth = 1;
                        math_start = ev_start;
                        math_is_display = true;
                    }
                    "m:oMath" => {
                        math_depth = 1;
                        math_start = ev_start;
                        math_is_display = false;
                    }
                    "w:pPr" => cur.ppr_depth += 1,
                    "w:rPr" => cur.rpr_depth += 1,
                    "w:ins" if cur.ppr_depth == 0 => {
                        cur.ins_depth += 1;
                        cur.push_markup_open("{+");
                    }
                    "w:moveTo" if cur.ppr_depth == 0 => {
                        cur.move_to_depth += 1;
                        cur.push_markup_open("{+");
                    }
                    "w:del" if cur.ppr_depth == 0 => {
                        cur.del_depth += 1;
                        cur.push_markup_open("{-");
                    }
                    "w:moveFrom" if cur.ppr_depth == 0 => {
                        cur.move_from_depth += 1;
                        cur.push_markup_open("{-");
                    }
                    "w:fldSimple" if cur.ppr_depth == 0 => {
                        let instr = e
                            .attributes()
                            .flatten()
                            .find(|a| a.key.as_ref() == "w:instr")
                            .map(|a| decode_attr_lossy(&a))
                            .unwrap_or_default();
                        let vis = cur.is_visible();
                        cur.simple_fields.push((instr, String::new(), vis));
                    }
                    "w:r" => {
                        cur.run_depth += 1;
                        cur.run_fld_begin = false;
                        cur.run_fld_sep = false;
                        cur.run_fld_end = false;
                    }
                    "w:t" => in_wt = true,
                    "w:delText" => in_del_text = true,
                    "w:instrText" => in_instr = true,
                    "w:delInstrText" => in_del_instr = true,
                    _ => cur.handle_inline_elem(e),
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || drawing_depth > 0 || txbx_depth > 0 || math_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    "w:drawing" => cur.push_visible_str("[Figure]"),
                    "w:fldSimple" if cur.ppr_depth == 0 => {
                        if cur.is_visible() {
                            let instr = e
                                .attributes()
                                .flatten()
                                .find(|a| a.key.as_ref() == "w:instr")
                                .map(|a| decode_attr_lossy(&a))
                                .unwrap_or_default();
                            let marker = format_compact_field_marker(&instr, "");
                            if !marker.is_empty() {
                                cur.push_field_or_out(&marker);
                            }
                        }
                    }
                    _ => cur.handle_inline_elem(e),
                }
            }
            Event::Text(_) | Event::GeneralRef(_) => {
                if fallback_depth > 0 || drawing_depth > 0 || txbx_depth > 0 || math_depth > 0 {
                    continue;
                }
                let t = match event {
                    Event::Text(ref e) => e.xml10_content(),
                    Event::GeneralRef(ref e) => match wordx_span::decode_general_ref(e) {
                        Ok(c) => c,
                        Err(_) => continue,
                    },
                    _ => unreachable!(),
                };
                if in_instr && cur.field_depth > 0 {
                    if !cur.field_after_sep && cur.is_visible() {
                        field_instr.push_str(&t);
                    }
                    continue;
                }
                if in_del_instr && cur.field_depth > 0 {
                    if !cur.field_after_sep
                        && cur.view != ReadView::Final
                        && ((cur.view == ReadView::Original
                            && cur.ins_depth == 0
                            && cur.move_to_depth == 0)
                            || (cur.view == ReadView::Markup && field_begin_del_depth > 0))
                    {
                        field_instr.push_str(&t);
                    }
                    continue;
                }
                if in_del_text && cur.del_depth > 0 {
                    if cur.view != ReadView::Final {
                        cur.push_field_or_out(&t);
                    }
                } else if in_wt && cur.del_depth == 0 && cur.is_visible() {
                    cur.push_field_or_out(&t);
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:drawing" {
                    drawing_depth = drawing_depth.saturating_sub(1);
                    if drawing_depth == 0 {
                        cur.push_visible_str("[Figure]");
                    }
                    continue;
                }
                if drawing_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:txbxContent" {
                    txbx_depth = txbx_depth.saturating_sub(1);
                    continue;
                }
                if txbx_depth > 0 {
                    continue;
                }
                if math_depth > 0 {
                    if matches!(qn.as_ref(), "m:oMath" | "m:oMathPara") {
                        math_depth -= 1;
                        if math_depth == 0 && cur.is_visible() {
                            let frag = &para_xml[math_start..ev_end];
                            let latex = extract_readable_math(frag);
                            if math_is_display {
                                cur.push_field_or_out(&format!("$${latex}$$"));
                            } else {
                                cur.push_field_or_out(&format!("${latex}$"));
                            }
                        }
                    }
                    continue;
                }
                match qn.as_ref() {
                    "w:t" => in_wt = false,
                    "w:delText" => in_del_text = false,
                    "w:instrText" => in_instr = false,
                    "w:delInstrText" => in_del_instr = false,
                    "w:pPr" => cur.ppr_depth = cur.ppr_depth.saturating_sub(1),
                    "w:rPr" => cur.rpr_depth = cur.rpr_depth.saturating_sub(1),
                    "w:r" => {
                        cur.run_depth = cur.run_depth.saturating_sub(1);
                        if cur.run_fld_begin {
                            if cur.field_depth == 0 {
                                field_instr.clear();
                                cur.field_disp.clear();
                                cur.field_after_sep = false;
                                field_begin_del_depth = cur.del_depth;
                            }
                            cur.field_depth += 1;
                        } else if cur.run_fld_sep && cur.field_depth == 1 {
                            cur.field_after_sep = true;
                        } else if cur.run_fld_end && cur.field_depth > 0 {
                            cur.field_depth -= 1;
                            if cur.field_depth == 0 {
                                let show_field = cur.is_visible()
                                    || (cur.view == ReadView::Original
                                        && field_begin_del_depth > 0
                                        && cur.ins_depth == 0
                                        && cur.move_to_depth == 0);
                                if show_field {
                                    let marker =
                                        format_compact_field_marker(&field_instr, &cur.field_disp);
                                    if let Some((_, disp, _)) = cur.simple_fields.last_mut() {
                                        disp.push_str(&marker);
                                    } else {
                                        cur.out.push_str(&marker);
                                    }
                                }
                                field_begin_del_depth = 0;
                            }
                        }
                    }
                    "w:fldSimple" if cur.ppr_depth == 0 => {
                        if let Some((instr, disp, vis)) = cur.simple_fields.pop()
                            && (vis || cur.is_visible())
                        {
                            let marker = format_compact_field_marker(&instr, &disp);
                            cur.push_field_or_out(&marker);
                        }
                    }
                    "w:ins" if cur.ppr_depth == 0 => {
                        cur.push_markup_close("+}");
                        cur.ins_depth = cur.ins_depth.saturating_sub(1);
                    }
                    "w:moveTo" if cur.ppr_depth == 0 => {
                        cur.push_markup_close("+}");
                        cur.move_to_depth = cur.move_to_depth.saturating_sub(1);
                    }
                    "w:del" if cur.ppr_depth == 0 => {
                        cur.push_markup_close("-}");
                        cur.del_depth = cur.del_depth.saturating_sub(1);
                    }
                    "w:moveFrom" if cur.ppr_depth == 0 => {
                        cur.push_markup_close("-}");
                        cur.move_from_depth = cur.move_from_depth.saturating_sub(1);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    cur.out
}

#[derive(Debug, Clone, Serialize)]
pub struct ValidateWarning {
    pub kind: String,
    pub message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct ValidateOut {
    pub ok: bool,
    pub ignorable_ok: bool,
    pub missing_ignorable_prefixes: Vec<String>,
    pub citation_report: wordx_cite::CitationValidationReport,
    pub zotero_track_changes_hazards: Vec<ZoteroTrackChangeHazard>,
    pub broken_hyperlinks: Vec<BrokenHyperlink>,
    pub bookmark_errors: Vec<BookmarkIssue>,
    pub part_errors: Vec<String>,
    pub duplicate_zip_entries: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub case_colliding_zip_entries: Vec<Vec<String>>,
    pub duplicate_docpr_ids: Vec<DocPrDuplicate>,
    pub unused_media_count: usize,
    pub unused_media_bytes: u64,
    pub unused_media_parts: Vec<String>,
    pub security_audit: SecurityAuditReport,
    pub warnings: Vec<ValidateWarning>,
}

fn check_xml_well_formed(xml: &str) -> Result<(), String> {
    verify_well_formed_part_xml(xml).map_err(|e| e.to_string())
}

fn is_valid_iso8601_xsd_datetime(raw: &str) -> bool {
    fn parse_exact_digits(s: &str, len: usize) -> Option<u32> {
        if s.len() != len || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse::<u32>().ok()
    }

    let v = raw.trim();
    let Some((date_part, time_tz)) = v.split_once('T') else {
        return false;
    };
    let mut date_segs = date_part.split('-');
    let (Some(y_s), Some(m_s), Some(d_s), None) = (
        date_segs.next(),
        date_segs.next(),
        date_segs.next(),
        date_segs.next(),
    ) else {
        return false;
    };
    let (Some(year), Some(month), Some(day)) = (
        parse_exact_digits(y_s, 4),
        parse_exact_digits(m_s, 2),
        parse_exact_digits(d_s, 2),
    ) else {
        return false;
    };
    let is_leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap {
                29
            } else {
                28
            }
        }
        _ => return false,
    };
    if !(1..=max_day).contains(&day) {
        return false;
    }

    let time_no_tz = if let Some(stripped) = time_tz.strip_suffix('Z') {
        stripped
    } else if let Some(idx) = time_tz.find(['+', '-']) {
        let (t, tz) = time_tz.split_at(idx);
        let tz_body = &tz[1..];
        let Some((tz_h, tz_m)) = tz_body.split_once(':') else {
            return false;
        };
        let (Some(th), Some(tm)) = (parse_exact_digits(tz_h, 2), parse_exact_digits(tz_m, 2))
        else {
            return false;
        };
        if th > 23 || tm > 59 {
            return false;
        }
        t
    } else {
        time_tz
    };

    let hms = if let Some((hms_part, frac)) = time_no_tz.split_once('.') {
        if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        hms_part
    } else {
        time_no_tz
    };

    let mut t_segs = hms.split(':');
    let (Some(h_s), Some(min_s), Some(s_s), None) =
        (t_segs.next(), t_segs.next(), t_segs.next(), t_segs.next())
    else {
        return false;
    };
    let (Some(hh), Some(mm), Some(ss)) = (
        parse_exact_digits(h_s, 2),
        parse_exact_digits(min_s, 2),
        parse_exact_digits(s_s, 2),
    ) else {
        return false;
    };
    hh <= 23 && mm <= 59 && ss <= 60
}

fn validate_core_properties_xml(xml: &str, part_errors: &mut Vec<String>) {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut capture: Option<(String, String, String)> = None;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                depth += 1;
                if depth == 2 {
                    capture = Some((
                        e.name().as_ref().to_string(),
                        e.local_name().as_ref().to_string(),
                        String::new(),
                    ));
                }
            }
            Ok(Event::Empty(ref e)) => {
                if depth == 1 {
                    let qname = e.name().as_ref().to_string();
                    let local_name = e.local_name();
                    let local = local_name.as_ref();
                    if matches!(local, "lastPrinted" | "created" | "modified") {
                        part_errors.push(format!(
                            "docProps/core.xml: empty <{qname}/> element (expected non-empty ISO-8601 xsd:dateTime)"
                        ));
                    } else if local == "revision" {
                        part_errors.push(format!(
                            "docProps/core.xml: empty <{qname}/> element (expected non-empty integer)"
                        ));
                    }
                }
            }
            Ok(Event::Text(ref e)) => {
                if let Some((_, _, ref mut buf)) = capture {
                    buf.push_str(&e.xml10_content());
                }
            }
            Ok(Event::CData(ref e)) => {
                if let Some((_, _, ref mut buf)) = capture {
                    buf.push_str(e.as_ref());
                }
            }
            Ok(Event::GeneralRef(ref e)) => {
                if let Some((_, _, ref mut buf)) = capture
                    && let Ok(decoded) = wordx_span::decode_general_ref(e)
                {
                    buf.push_str(&decoded);
                }
            }
            Ok(Event::End(_)) => {
                if depth == 2
                    && let Some((qname, local, val)) = capture.take()
                {
                    let trimmed = val.trim();
                    if matches!(local.as_str(), "lastPrinted" | "created" | "modified") {
                        if trimmed.is_empty() {
                            part_errors.push(format!(
                                "docProps/core.xml: empty <{qname}> element (expected non-empty ISO-8601 xsd:dateTime)"
                            ));
                        } else if !is_valid_iso8601_xsd_datetime(trimmed) {
                            part_errors.push(format!(
                                "docProps/core.xml: invalid ISO-8601 xsd:dateTime '{trimmed}' in <{qname}>"
                            ));
                        }
                    } else if local == "revision"
                        && (trimmed.is_empty() || trimmed.parse::<u64>().is_err())
                    {
                        part_errors.push(format!(
                            "docProps/core.xml: invalid integer '{trimmed}' in <{qname}>"
                        ));
                    }
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
}

fn validate_app_properties_xml(xml: &str, part_errors: &mut Vec<String>) {
    fn classify_app_prop(local: &str) -> Option<&'static str> {
        match local {
            "TotalTime"
            | "Pages"
            | "Words"
            | "Characters"
            | "CharactersWithSpaces"
            | "Lines"
            | "Paragraphs"
            | "Slides"
            | "Notes"
            | "HiddenSlides"
            | "MMClips" => Some("int"),
            "ScaleCrop" | "LinksUpToDate" | "SharedDoc" | "HyperlinksChanged" => Some("bool"),
            _ => None,
        }
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut capture: Option<(String, String, String)> = None;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                depth += 1;
                if depth == 2 {
                    capture = Some((
                        e.name().as_ref().to_string(),
                        e.local_name().as_ref().to_string(),
                        String::new(),
                    ));
                }
            }
            Ok(Event::Empty(ref e)) => {
                if depth == 1 {
                    let qname = e.name().as_ref().to_string();
                    if let Some(kind) = classify_app_prop(e.local_name().as_ref()) {
                        let expected = if kind == "int" {
                            "non-empty integer"
                        } else {
                            "non-empty boolean (true/false/1/0)"
                        };
                        part_errors.push(format!(
                            "docProps/app.xml: empty <{qname}/> element (expected {expected})"
                        ));
                    }
                }
            }
            Ok(Event::Text(ref e)) => {
                if let Some((_, _, ref mut buf)) = capture {
                    buf.push_str(&e.xml10_content());
                }
            }
            Ok(Event::CData(ref e)) => {
                if let Some((_, _, ref mut buf)) = capture {
                    buf.push_str(e.as_ref());
                }
            }
            Ok(Event::GeneralRef(ref e)) => {
                if let Some((_, _, ref mut buf)) = capture
                    && let Ok(decoded) = wordx_span::decode_general_ref(e)
                {
                    buf.push_str(&decoded);
                }
            }
            Ok(Event::End(_)) => {
                if depth == 2
                    && let Some((qname, local, val)) = capture.take()
                    && let Some(kind) = classify_app_prop(local.as_str())
                {
                    let trimmed = val.trim();
                    match kind {
                        "int" => {
                            if trimmed.is_empty() || trimmed.parse::<i64>().is_err() {
                                part_errors.push(format!(
                                    "docProps/app.xml: invalid integer '{trimmed}' in <{qname}>"
                                ));
                            }
                        }
                        _ => {
                            if !matches!(trimmed, "true" | "false" | "1" | "0") {
                                part_errors.push(format!(
                                    "docProps/app.xml: invalid boolean '{trimmed}' in <{qname}> (expected true/false/1/0)"
                                ));
                            }
                        }
                    }
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
}

fn check_root_mc_ignorable(xml: &str) -> Result<(), String> {
    let mut reader = Reader::from_str(xml);
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                let mut namespaces: Vec<String> = Vec::new();
                let mut mc_ignorable: Vec<String> = Vec::new();
                for attr in e.attributes().flatten() {
                    let k = attr.key.as_ref();
                    if let Some(prefix) = k.strip_prefix("xmlns:") {
                        namespaces.push(prefix.to_string());
                    } else if k == "mc:Ignorable" {
                        mc_ignorable = decode_attr_lossy(&attr)
                            .split_whitespace()
                            .map(str::to_string)
                            .collect();
                    }
                }
                let missing: Vec<&str> = mc_ignorable
                    .iter()
                    .filter(|p| !namespaces.iter().any(|ns| ns == *p))
                    .map(String::as_str)
                    .collect();
                if !missing.is_empty() {
                    return Err(format!("missing mc:Ignorable namespaces {:?}", missing));
                }
                return Ok(());
            }
            Ok(Event::Eof) => return Ok(()),
            Ok(_) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
}

fn validate_content_types(ct_xml: &str, pkg: &DocxPackage, errors: &mut Vec<String>) {
    let mut default_exts: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut override_parts: std::collections::HashSet<String> = std::collections::HashSet::new();

    let mut reader = Reader::from_str(ct_xml);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                let lname = e.local_name();
                if lname.as_ref() == "Default" {
                    let mut ext = None;
                    let mut ctype = None;
                    for attr in e.attributes().flatten() {
                        let val = decode_attr_lossy(&attr);
                        match attr.key.as_ref() {
                            "Extension" => {
                                ext = Some(val.to_ascii_lowercase());
                            }
                            "ContentType" => {
                                ctype = Some(val);
                            }
                            _ => {}
                        }
                    }
                    if let (Some(k), Some(v)) = (ext, ctype) {
                        default_exts.insert(k, v);
                    }
                } else if lname.as_ref() == "Override" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "PartName" {
                            override_parts.insert(decode_attr_lossy(&attr));
                        }
                    }
                }
            }
            Err(e) => {
                errors.push(format!("[Content_Types].xml: XML error: {e}"));
                return;
            }
            _ => {}
        }
    }

    match default_exts.get("rels").map(String::as_str) {
        Some("application/vnd.openxmlformats-package.relationships+xml") => {}
        Some(other) => errors.push(format!(
            "[Content_Types].xml: invalid .rels ContentType '{other}' (expected 'application/vnd.openxmlformats-package.relationships+xml')"
        )),
        None => errors.push(
            "[Content_Types].xml: missing <Default Extension=\"rels\" .../>".to_string(),
        ),
    }

    if !override_parts.contains("/word/document.xml") {
        errors.push(
            "[Content_Types].xml: missing <Override PartName=\"/word/document.xml\" .../>"
                .to_string(),
        );
    }

    for part in pkg.part_names() {
        if part.ends_with('/') {
            continue;
        }
        if let Some(file_name) = part.strip_prefix("word/media/")
            && let Some((_, ext)) = file_name.rsplit_once('.')
        {
            let ext_lower = ext.to_ascii_lowercase();
            let abs_part = format!("/{part}");
            if !default_exts.contains_key(&ext_lower) && !override_parts.contains(&abs_part) {
                errors.push(format!(
                        "[Content_Types].xml: media part '{part}' missing <Default Extension=\"{ext_lower}\" .../>"
                    ));
            }
        }
    }
}

pub fn rels_part_for_source(part_name: &str) -> String {
    if part_name.is_empty() {
        return "_rels/.rels".to_string();
    }
    if let Some((dir, file)) = part_name.rsplit_once('/') {
        format!("{dir}/_rels/{file}.rels")
    } else {
        format!("_rels/{part_name}.rels")
    }
}

fn check_media_magic(part: &str, prefix: &[u8]) -> Option<String> {
    let base = part.rsplit('/').next().unwrap_or(part);
    let (_, ext) = base.rsplit_once('.')?;
    let ext_lower = ext.to_ascii_lowercase();
    let ok = match ext_lower.as_str() {
        "png" => prefix.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" | "jpeg" => prefix.starts_with(&[0xFF, 0xD8, 0xFF]),
        "gif" => prefix.starts_with(b"GIF87a") || prefix.starts_with(b"GIF89a"),
        "webp" => prefix.len() >= 12 && &prefix[0..4] == b"RIFF" && &prefix[8..12] == b"WEBP",
        "tif" | "tiff" => {
            prefix.starts_with(b"II*\0")
                || prefix.starts_with(b"MM\0*")
                || prefix.starts_with(b"II+\0")
                || prefix.starts_with(b"MM\0+")
        }
        "bmp" => prefix.starts_with(b"BM"),
        "emf" => {
            prefix.len() >= 44
                && prefix[0..4] == [0x01, 0x00, 0x00, 0x00]
                && &prefix[40..44] == b" EMF"
        }
        "wmf" => {
            prefix.starts_with(&[0xD7, 0xCD, 0xC6, 0x9A])
                || prefix.starts_with(&[0x01, 0x00, 0x09, 0x00])
                || prefix.starts_with(&[0x02, 0x00, 0x09, 0x00])
        }
        "svg" => {
            let trimmed = prefix
                .strip_prefix(b"\xEF\xBB\xBF")
                .unwrap_or(prefix)
                .trim_ascii_start();
            let head: String = trimmed
                .iter()
                .take(16)
                .map(|b| (*b as char).to_ascii_lowercase())
                .collect();
            head.starts_with("<?xml")
                || head.starts_with("<svg")
                || head.starts_with("<!--")
                || head.starts_with("<!doctype")
        }
        _ => return None,
    };
    if ok {
        None
    } else {
        Some(format!(
            "[MEDIA-MAGIC] {part}: file header does not match .{ext_lower} signature"
        ))
    }
}

fn parse_declared_rel_ids(rels_xml: &str) -> Result<std::collections::HashSet<String>, String> {
    let mut ids = std::collections::HashSet::new();
    let mut reader = Reader::from_str(rels_xml);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == "Relationship" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "Id" {
                            ids.insert(decode_attr_lossy(&attr));
                        }
                    }
                }
            }
            Err(e) => return Err(e.to_string()),
            _ => {}
        }
    }
    Ok(ids)
}

fn validate_rels_targets(rels_part: &str, rels_xml: &str, part_errors: &mut Vec<String>) {
    let mut reader = Reader::from_str(rels_xml);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e))
                if e.local_name().as_ref() == "Relationship" =>
            {
                let mut id = String::new();
                let mut target = None;
                let mut is_external = false;
                for attr in e.attributes().flatten() {
                    let val = decode_attr_lossy(&attr);
                    match attr.key.as_ref() {
                        "Id" => id = val,
                        "Target" => target = Some(val),
                        "TargetMode" => {
                            is_external = val.trim().eq_ignore_ascii_case("external");
                        }
                        _ => {}
                    }
                }
                if !is_external
                    && let Some(t) = target
                    && !t.starts_with('#')
                    && let Err(err) = resolve_rel_target_checked(rels_part, &t)
                {
                    let rel_label = if id.is_empty() { "?" } else { id.as_str() };
                    part_errors.push(format!(
                        "{rels_part}: Relationship '{rel_label}' unsafe Target '{t}': {err}"
                    ));
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
thread_local! {
    static CHECK_SINGLE_DOCX_OPEN_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static CHECK_SINGLE_DOC_INDEX_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PART_XML_PARSE_COUNTS: std::cell::RefCell<BTreeMap<String, usize>> =
        const { std::cell::RefCell::new(BTreeMap::new()) };
}

fn record_part_xml_parse(_part_name: &str) {
    #[cfg(test)]
    PART_XML_PARSE_COUNTS.with(|m| {
        *m.borrow_mut().entry(_part_name.to_string()).or_insert(0) += 1;
    });
}

fn scan_part_counted(part_name: &str, xml: &str) -> PartValidationScan {
    record_part_xml_parse(part_name);
    PartValidationScan::scan(part_name, xml)
}

fn parse_part_index_counted(part_name: &str, xml: &str) -> Result<DocumentIndex, String> {
    record_part_xml_parse(part_name);
    DocumentIndex::parse(xml).map_err(|e| e.to_string())
}

fn parse_part_index_strict_counted(
    part_name: &str,
    xml: &str,
    collect_hyperlink_rids: bool,
) -> Result<(DocumentIndex, Vec<String>), String> {
    record_part_xml_parse(part_name);
    DocumentIndex::parse_strict(xml, collect_hyperlink_rids).map_err(|e| e.to_string())
}

pub(crate) fn open_docx_counted(path: &Path) -> Result<DocxPackage, String> {
    #[cfg(test)]
    CHECK_SINGLE_DOCX_OPEN_COUNT.with(|c| c.set(c.get() + 1));
    DocxPackage::open(path).map_err(|e| e.to_string())
}

pub(crate) fn parse_doc_index_counted(doc_xml: &str) -> Result<DocumentIndex, String> {
    #[cfg(test)]
    CHECK_SINGLE_DOC_INDEX_COUNT.with(|c| c.set(c.get() + 1));
    record_part_xml_parse("word/document.xml");
    DocumentIndex::parse(doc_xml).map_err(|e| e.to_string())
}

#[cfg(test)]
pub(crate) fn reset_counted_io() {
    CHECK_SINGLE_DOCX_OPEN_COUNT.with(|c| c.set(0));
    CHECK_SINGLE_DOC_INDEX_COUNT.with(|c| c.set(0));
    PART_XML_PARSE_COUNTS.with(|m| m.borrow_mut().clear());
}

#[cfg(test)]
pub(crate) fn counted_io_counts() -> (usize, usize) {
    let opens = CHECK_SINGLE_DOCX_OPEN_COUNT.with(|c| c.get());
    let indexes = CHECK_SINGLE_DOC_INDEX_COUNT.with(|c| c.get());
    (opens, indexes)
}

#[cfg(test)]
pub(crate) fn part_xml_parse_count(part_name: &str) -> usize {
    PART_XML_PARSE_COUNTS.with(|m| m.borrow().get(part_name).copied().unwrap_or(0))
}

fn is_core_validate_part(part_name: &str) -> bool {
    part_name.ends_with(".rels")
        || matches!(
            part_name,
            "[Content_Types].xml"
                | "word/document.xml"
                | "word/footnotes.xml"
                | "word/endnotes.xml"
                | "word/settings.xml"
                | "word/styles.xml"
                | "word/numbering.xml"
                | "docProps/core.xml"
                | "docProps/app.xml"
                | "docProps/custom.xml"
        )
        || ((part_name.starts_with("word/header")
            || part_name.starts_with("word/footer")
            || part_name.starts_with("word/comments"))
            && part_name.ends_with(".xml"))
}

fn rels_references_media_or_external(owner_part: &str, rels_xml: &str) -> bool {
    let mut reader = Reader::from_str(rels_xml);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => return false,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() != "Relationship" {
                    continue;
                }
                let mut target: Option<String> = None;
                let mut is_external = false;
                for attr in e.attributes().flatten() {
                    let val = decode_attr_lossy(&attr);
                    match attr.key.as_ref() {
                        "Target" => target = Some(val.trim().to_string()),
                        "TargetMode" => {
                            is_external = val.trim().eq_ignore_ascii_case("External");
                        }
                        _ => {}
                    }
                }
                if is_external {
                    return true;
                }
                if let Some(t) = target
                    && resolve_rel_target(owner_part, &t).starts_with("word/media/")
                {
                    return true;
                }
            }
            _ => {}
        }
    }
}

fn collect_extra_validate_xml_parts(
    part_names: &[String],
    decoded_parts: &BTreeMap<String, String>,
) -> Vec<String> {
    let existing_parts: std::collections::HashSet<&str> =
        part_names.iter().map(String::as_str).collect();
    let mut extra = BTreeSet::new();
    for (rels_path, rels_xml) in decoded_parts {
        if !rels_path.ends_with(".rels") {
            continue;
        }
        let Some(owner_part) = source_part_for_rels(rels_path) else {
            continue;
        };
        if owner_part.is_empty()
            || !owner_part.ends_with(".xml")
            || is_core_validate_part(&owner_part)
            || !existing_parts.contains(owner_part.as_str())
        {
            continue;
        }
        if rels_references_media_or_external(&owner_part, rels_xml) {
            extra.insert(owner_part);
        }
    }
    extra.into_iter().collect()
}

fn decode_batch_into_maps(
    raw_parts: BTreeMap<String, Vec<u8>>,
    decoded_parts: &mut BTreeMap<String, String>,
    decode_errors: &mut BTreeMap<String, String>,
) {
    for (part, bytes) in raw_parts {
        match decode_xml_bytes_to_string(&part, bytes) {
            Ok(text) => {
                decoded_parts.insert(part, text);
            }
            Err(err) => {
                decode_errors.insert(part, err.to_string());
            }
        }
    }
}

struct ValidateArtifacts {
    report: ValidateOut,
    part_names: Vec<String>,
    doc_xml: String,
    idx: DocumentIndex,
    decoded_parts: BTreeMap<String, String>,
    decode_errors: BTreeMap<String, String>,
}

pub fn build_validate_report(path: &Path) -> Result<ValidateOut, String> {
    let pkg = open_docx_counted(path)?;
    Ok(build_validate_report_from_pkg(&pkg)?.report)
}

pub fn build_validate_report_from_cached(
    pkg: &DocxPackage,
    doc_xml: &str,
    idx: &DocumentIndex,
) -> Result<ValidateOut, String> {
    let (report, _, _, _) = build_validate_report_core(pkg, doc_xml, idx)?;
    Ok(report)
}

fn build_validate_report_from_pkg(pkg: &DocxPackage) -> Result<ValidateArtifacts, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = parse_doc_index_counted(&doc_xml)?;
    let (report, part_names, decoded_parts, decode_errors) =
        build_validate_report_core(pkg, &doc_xml, &idx)?;
    Ok(ValidateArtifacts {
        report,
        part_names,
        doc_xml,
        idx,
        decoded_parts,
        decode_errors,
    })
}

fn build_validate_report_core(
    pkg: &DocxPackage,
    doc_xml: &str,
    idx: &DocumentIndex,
) -> Result<
    (
        ValidateOut,
        Vec<String>,
        BTreeMap<String, String>,
        BTreeMap<String, String>,
    ),
    String,
> {
    let part_names = pkg.part_names();
    let batch_targets: Vec<&str> = part_names
        .iter()
        .filter(|p| is_core_validate_part(p) && p.as_str() != "word/document.xml")
        .map(String::as_str)
        .collect();
    let raw_parts = pkg
        .read_parts_batch(&batch_targets)
        .map_err(|e| e.to_string())?;

    let mut decoded_parts: BTreeMap<String, String> = BTreeMap::new();
    let mut decode_errors: BTreeMap<String, String> = BTreeMap::new();
    decode_batch_into_maps(raw_parts, &mut decoded_parts, &mut decode_errors);

    let extra_xml_targets = collect_extra_validate_xml_parts(&part_names, &decoded_parts);
    if !extra_xml_targets.is_empty() {
        let extra_refs: Vec<&str> = extra_xml_targets.iter().map(String::as_str).collect();
        let extra_raw = pkg
            .read_parts_batch(&extra_refs)
            .map_err(|e| e.to_string())?;
        decode_batch_into_maps(extra_raw, &mut decoded_parts, &mut decode_errors);
    }

    let mut cite_rep = validate_citations(doc_xml, idx);
    let mut zotero_track_changes_hazards = detect_zotero_track_changes_hazards(doc_xml, idx);

    let mut part_errors = Vec::new();

    // Single streaming validation scan per XML part.
    let doc_scan = scan_part_counted("word/document.xml", doc_xml);
    let mut scanned_xml_parts: BTreeMap<String, PartValidationScan> = BTreeMap::new();
    for (name, xml) in &decoded_parts {
        if name.ends_with(".xml") {
            scanned_xml_parts.insert(name.clone(), scan_part_counted(name, xml));
        }
    }

    if !pkg.has_part("[Content_Types].xml") {
        part_errors.push("missing [Content_Types].xml".to_string());
    } else if let Some(ct_xml) = decoded_parts.get("[Content_Types].xml") {
        if let Some(err) = scanned_xml_parts
            .get("[Content_Types].xml")
            .and_then(|s| s.well_formed_error.as_deref())
        {
            part_errors.push(format!("[Content_Types].xml: XML error: {err}"));
        } else {
            validate_content_types(ct_xml, &pkg, &mut part_errors);
        }
    } else if let Some(err) = decode_errors.get("[Content_Types].xml") {
        part_errors.push(format!(
            "[Content_Types].xml: unreadable XML/ZIP part: {err}"
        ));
    }

    let doc_rels_xml = if let Some(s) = decoded_parts.get("word/_rels/document.xml.rels") {
        Some(s.as_str())
    } else {
        if let Some(err) = decode_errors.get("word/_rels/document.xml.rels") {
            part_errors.push(format!(
                "word/_rels/document.xml.rels: unreadable XML/ZIP part: {err}"
            ));
        }
        None
    };

    let mut broken_hyperlinks = if let Some(rels_xml) = doc_rels_xml {
        validate_hyperlinks_from_scan(&doc_scan, rels_xml)
    } else {
        Vec::new()
    };

    let mut bookmark_errors = doc_scan.bookmark_issues.clone();

    let declared_rels = match doc_rels_xml {
        Some(rels_xml) => {
            if let Err(e) = check_xml_well_formed(rels_xml) {
                part_errors.push(format!("word/_rels/document.xml.rels: XML error: {e}"));
            }
            validate_rels_targets("word/_rels/document.xml.rels", rels_xml, &mut part_errors);
            match parse_declared_rel_ids(rels_xml) {
                Ok(ids) => Some(ids),
                Err(e) => {
                    part_errors.push(format!("word/_rels/document.xml.rels: XML error: {e}"));
                    None
                }
            }
        }
        None => None,
    };

    if let Some(ref e) = doc_scan.well_formed_error {
        part_errors.push(format!("word/document.xml: XML error: {e}"));
    }
    let empty_rels = std::collections::HashSet::new();
    doc_scan.evaluate_doc_invariants(
        "word/document.xml",
        Some((
            "word/_rels/document.xml.rels",
            declared_rels.as_ref().unwrap_or(&empty_rels),
        )),
        &mut part_errors,
    );

    let mut story_scans_for_refusal_check: Vec<(&str, &PartValidationScan)> = Vec::new();

    for part_name in &part_names {
        let is_indexable = (part_name.starts_with("word/header")
            || part_name.starts_with("word/footer"))
            && part_name.ends_with(".xml")
            || matches!(
                part_name.as_str(),
                "word/footnotes.xml" | "word/endnotes.xml" | "word/comments.xml"
            );
        let is_extra_rels =
            part_name.ends_with(".rels") && part_name != "word/_rels/document.xml.rels";
        let is_other_xml = matches!(
            part_name.as_str(),
            "_rels/.rels"
                | "word/settings.xml"
                | "word/numbering.xml"
                | "docProps/core.xml"
                | "docProps/app.xml"
                | "docProps/custom.xml"
                | "word/commentsExtended.xml"
                | "word/commentsIds.xml"
                | "word/styles.xml"
        );
        if is_indexable {
            if let Some(xml) = decoded_parts.get(part_name) {
                let scan = scanned_xml_parts.get(part_name);
                if let Some(err) = scan.and_then(|s| s.well_formed_error.as_deref()) {
                    part_errors.push(format!("{part_name}: XML error: {err}"));
                }
                match parse_part_index_counted(part_name, xml) {
                    Ok(p_idx) => {
                        if !p_idx.ignorable_ok {
                            part_errors.push(format!(
                                "{part_name}: missing mc:Ignorable prefixes {:?}",
                                p_idx.missing_ignorable_prefixes
                            ));
                        }
                        let rels_part = rels_part_for_source(part_name);
                        let part_rels_xml = decoded_parts.get(&rels_part).map(String::as_str);
                        let part_rels_ids = part_rels_xml
                            .and_then(|rxml| parse_declared_rel_ids(rxml).ok())
                            .unwrap_or_default();
                        if let Some(scan) = scan {
                            scan.evaluate_doc_invariants(
                                part_name,
                                Some((rels_part.as_str(), &part_rels_ids)),
                                &mut part_errors,
                            );
                        }
                        if part_name != "word/comments.xml" {
                            if let Some(scan) = scan {
                                story_scans_for_refusal_check.push((part_name.as_str(), scan));
                                for mut h in
                                    validate_hyperlinks_from_scan(scan, part_rels_xml.unwrap_or(""))
                                {
                                    if h.reason.contains("word/_rels/document.xml.rels") {
                                        h.reason = h
                                            .reason
                                            .replace("word/_rels/document.xml.rels", &rels_part);
                                    }
                                    h.reason = format!("{part_name}: {}", h.reason);
                                    broken_hyperlinks.push(h);
                                }
                                for mut b in scan.bookmark_issues.clone() {
                                    b.message = format!("{part_name}: {}", b.message);
                                    bookmark_errors.push(b);
                                }
                            }
                            if matches!(
                                part_name.as_str(),
                                "word/footnotes.xml" | "word/endnotes.xml"
                            ) {
                                let note_cites = validate_citations(xml, &p_idx);
                                cite_rep.total_fields += note_cites.total_fields;
                                cite_rep.zotero_items += note_cites.zotero_items;
                                cite_rep.zotero_bibs += note_cites.zotero_bibs;
                                cite_rep.endnote_cites += note_cites.endnote_cites;
                                cite_rep.endnote_bibs += note_cites.endnote_bibs;
                                cite_rep.mendeley_cites += note_cites.mendeley_cites;
                                cite_rep.noteexpress_cites += note_cites.noteexpress_cites;
                                for err in note_cites.errors {
                                    part_errors.push(format!(
                                        "{part_name}: citation field {} ({:?}): {}",
                                        err.field_index, err.kind, err.message
                                    ));
                                    cite_rep.errors.push(err);
                                }
                                zotero_track_changes_hazards
                                    .extend(detect_zotero_track_changes_hazards(xml, &p_idx));
                            }
                        }
                    }
                    Err(e) => part_errors.push(format!("{part_name}: XML/index error: {e}")),
                }
            } else if let Some(err) = decode_errors.get(part_name) {
                part_errors.push(format!("{part_name}: unreadable XML/ZIP part: {err}"));
            }
        } else if is_other_xml || is_extra_rels {
            if let Some(xml) = decoded_parts.get(part_name) {
                if is_extra_rels {
                    if let Err(e) = check_xml_well_formed(xml) {
                        part_errors.push(format!("{part_name}: XML error: {e}"));
                    } else {
                        validate_rels_targets(part_name, xml, &mut part_errors);
                    }
                } else if let Some(scan) = scanned_xml_parts.get(part_name) {
                    if let Some(ref e) = scan.well_formed_error {
                        part_errors.push(format!("{part_name}: XML error: {e}"));
                    } else {
                        if !scan.missing_root_ignorable.is_empty() {
                            part_errors.push(format!(
                                "{part_name}: missing mc:Ignorable namespaces {:?}",
                                scan.missing_root_ignorable
                            ));
                        }
                        if part_name == "docProps/core.xml" {
                            validate_core_properties_xml(xml, &mut part_errors);
                        } else if part_name == "docProps/app.xml" {
                            validate_app_properties_xml(xml, &mut part_errors);
                        }
                    }
                }
            } else if let Some(err) = decode_errors.get(part_name) {
                part_errors.push(format!("{part_name}: unreadable XML/ZIP part: {err}"));
            }
        } else if part_name != "[Content_Types].xml" && part_name != "word/_rels/document.xml.rels"
        {
            if let Some(scan) = scanned_xml_parts.get(part_name) {
                if let Some(ref e) = scan.well_formed_error {
                    part_errors.push(format!("{part_name}: XML error: {e}"));
                } else if !scan.missing_root_ignorable.is_empty() {
                    part_errors.push(format!(
                        "{part_name}: missing mc:Ignorable namespaces {:?}",
                        scan.missing_root_ignorable
                    ));
                }
            } else if let Some(err) = decode_errors.get(part_name) {
                part_errors.push(format!("{part_name}: unreadable XML/ZIP part: {err}"));
            }
        }
    }

    for issue in lint_word_windows_refusal_from_scans(
        &part_names,
        &doc_scan,
        scanned_xml_parts.get("word/settings.xml"),
        scanned_xml_parts.get("word/numbering.xml"),
        decoded_parts.get("docProps/custom.xml").map(String::as_str),
        &story_scans_for_refusal_check,
        true,
    ) {
        let loc = issue
            .para_idx
            .map(|p| format!(" (p{p})"))
            .unwrap_or_default();
        part_errors.push(format!("[{}]{}: {}", issue.code, loc, issue.message));
    }

    let mut duplicate_zip_entries = Vec::new();
    for (dup_name, count) in pkg.duplicate_zip_entries() {
        duplicate_zip_entries.push(dup_name.clone());
        part_errors.push(format!(
            "duplicate ZIP entry '{dup_name}' ({count} occurrences)"
        ));
    }

    let case_colliding_zip_entries = pkg.case_colliding_zip_entries();
    for group in &case_colliding_zip_entries {
        part_errors.push(format!(
            "[PKG-CASE-COLLISION] case-colliding ZIP entries: {}",
            group.join(", ")
        ));
    }

    let mut docpr_scans: Vec<(&str, &PartValidationScan)> = vec![("word/document.xml", &doc_scan)];
    for (part, scan) in &scanned_xml_parts {
        let is_docpr_part = ((part.starts_with("word/header") || part.starts_with("word/footer"))
            && part.ends_with(".xml"))
            || matches!(
                part.as_str(),
                "word/footnotes.xml" | "word/endnotes.xml" | "word/comments.xml"
            );
        if is_docpr_part {
            docpr_scans.push((part.as_str(), scan));
        }
    }
    let duplicate_docpr_ids = match find_duplicate_docpr_ids_from_scans(&docpr_scans) {
        Ok(dups) => {
            for d in &dups {
                part_errors.push(format!(
                    "duplicate wp:docPr id='{}' ({} occurrences in {:?})",
                    d.id, d.count, d.parts
                ));
            }
            dups
        }
        Err(_) => Vec::new(),
    };

    let mut xml_scans_all: Vec<(&str, &PartValidationScan)> =
        vec![("word/document.xml", &doc_scan)];
    let mut xml_scans_no_ct: Vec<(&str, &PartValidationScan)> =
        vec![("word/document.xml", &doc_scan)];
    let mut rels_refs: Vec<(&str, &str)> = Vec::new();
    for (name, xml) in &decoded_parts {
        if name.ends_with(".rels") {
            rels_refs.push((name.as_str(), xml.as_str()));
        }
    }
    for (name, scan) in &scanned_xml_parts {
        xml_scans_all.push((name.as_str(), scan));
        if name != "[Content_Types].xml" {
            xml_scans_no_ct.push((name.as_str(), scan));
        }
    }

    let mut warnings = Vec::new();
    let media_parts: Vec<(String, u64)> = if part_names
        .iter()
        .any(|p| p.starts_with("word/media/") && !p.ends_with('/'))
    {
        pkg.part_sizes()
            .map(|sizes| {
                sizes
                    .into_iter()
                    .filter(|(name, _)| name.starts_with("word/media/") && !name.ends_with('/'))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let media_names: Vec<&str> = media_parts.iter().map(|(n, _)| n.as_str()).collect();
    if !media_names.is_empty() {
        match pkg.read_part_prefixes_batch(&media_names, 256) {
            Ok(prefixes) => {
                for name in &media_names {
                    let prefix = prefixes.get(*name).map(Vec::as_slice).unwrap_or(&[]);
                    if let Some(msg) = check_media_magic(name, prefix) {
                        part_errors.push(msg);
                    }
                }
            }
            Err(e) => part_errors.push(format!("[MEDIA-MAGIC] failed reading media headers: {e}")),
        }
    }
    let (unused_media_parts, unused_media_bytes) = match audit_media_references_from_scans(
        &media_parts,
        &xml_scans_no_ct,
        &rels_refs,
    ) {
        Ok(audit) => {
            if !audit.unused_media_parts.is_empty() {
                warnings.push(ValidateWarning {
                        kind: "unused_media".to_string(),
                        message: format!(
                            "{} unreferenced word/media/* file(s) ({} bytes); run `wordx sanitize --prune-unused-media` to remove",
                            audit.unused_media_parts.len(),
                            audit.unused_media_bytes
                        ),
                        parts: audit.unused_media_parts.clone(),
                        bytes: Some(audit.unused_media_bytes),
                    });
            }
            (audit.unused_media_parts, audit.unused_media_bytes)
        }
        Err(_) => (Vec::new(), 0),
    };
    let unused_media_count = unused_media_parts.len();
    let security_audit = audit_package_security_from_scans(&part_names, &xml_scans_all, &rels_refs)
        .map_err(|e| e.to_string())?;
    if security_audit.ole_embeddings > 0 {
        let ole_parts: Vec<String> = security_audit
            .findings
            .iter()
            .filter(|f| f.kind == wordx_review::SecurityThreatKind::OleEmbedding)
            .map(|f| f.part.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        warnings.push(ValidateWarning {
            kind: "ole_embeddings".to_string(),
            message: format!(
                "{} benign OLE embedding(s) detected ({}); no VBA macros or ActiveX controls found",
                security_audit.ole_embeddings,
                ole_parts.join(", ")
            ),
            parts: ole_parts,
            bytes: None,
        });
    }

    let ok = idx.ignorable_ok
        && cite_rep.is_ok()
        && broken_hyperlinks.is_empty()
        && bookmark_errors.is_empty()
        && part_errors.is_empty()
        && security_audit.is_clean;
    let report = ValidateOut {
        ok,
        ignorable_ok: idx.ignorable_ok,
        missing_ignorable_prefixes: idx.missing_ignorable_prefixes.clone(),
        citation_report: cite_rep,
        zotero_track_changes_hazards,
        broken_hyperlinks,
        bookmark_errors,
        part_errors,
        duplicate_zip_entries,
        case_colliding_zip_entries,
        duplicate_docpr_ids,
        unused_media_count,
        unused_media_bytes,
        unused_media_parts,
        security_audit,
        warnings,
    };
    Ok((report, part_names, decoded_parts, decode_errors))
}

pub fn cmd_validate(path: &Path, json_out: bool) -> Result<(), String> {
    cmd_validate_with_opts(path, false, json_out)
}

pub fn cmd_validate_with_opts(path: &Path, strict: bool, json_out: bool) -> Result<(), String> {
    let mut out = build_validate_report(path)?;
    if strict && (!out.warnings.is_empty() || !out.zotero_track_changes_hazards.is_empty()) {
        out.ok = false;
    }
    let ok = out.ok;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
    } else if ok {
        println!(
            "[OK] XML well-formed across all checked parts, mc:Ignorable namespaces intact, hyperlinks valid, citations valid (Zotero={}, EndNote={}, Mendeley={}, NoteExpress={}).",
            out.citation_report.zotero_items,
            out.citation_report.endnote_cites,
            out.citation_report.mendeley_cites,
            out.citation_report.noteexpress_cites
        );
        for w in &out.zotero_track_changes_hazards {
            let loc = w
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            println!(
                "  [WARNING] Zotero Track Changes hazard at field {} ({loc}, cid={:?}): {} | {}",
                w.field_index,
                w.citation_id
                    .as_deref()
                    .map(crate::output::escape_terminal_text),
                crate::output::escape_terminal_text(&w.reason),
                crate::output::escape_terminal_text(&w.snippet)
            );
        }
        for w in &out.warnings {
            let msg = crate::output::escape_terminal_text(&w.message);
            if w.kind == "ole_embeddings" {
                println!("  [INFO] {msg}");
            } else {
                println!("  [WARNING] {msg}");
            }
        }
    } else {
        eprintln!("[FAILED] Validation failed:");
        if !out.ignorable_ok {
            eprintln!(
                "  - Missing mc:Ignorable namespaces: {:?}",
                out.missing_ignorable_prefixes
                    .iter()
                    .map(|p| crate::output::escape_terminal_text(p).into_owned())
                    .collect::<Vec<_>>()
            );
        }
        for e in &out.citation_report.errors {
            eprintln!(
                "  - Citation field {} ({:?}): {} | {}",
                e.field_index,
                e.kind,
                crate::output::escape_terminal_text(&e.message),
                crate::output::escape_terminal_text(&e.snippet)
            );
        }
        for h in &out.broken_hyperlinks {
            let loc = h
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            eprintln!(
                "  - Broken hyperlink #{} ({loc}, rId='{}', text='{}'): {}",
                h.index,
                crate::output::escape_terminal_text(&h.r_id),
                crate::output::escape_terminal_text(&h.text),
                crate::output::escape_terminal_text(&h.reason)
            );
        }
        for b in &out.bookmark_errors {
            let loc = b
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            let name = b.name.as_deref().unwrap_or("");
            eprintln!(
                "  - Bookmark issue [{}] ({loc}, id='{}', name='{}'): {}",
                crate::output::escape_terminal_text(&b.kind),
                crate::output::escape_terminal_text(&b.id),
                crate::output::escape_terminal_text(name),
                crate::output::escape_terminal_text(&b.message)
            );
        }
        for err in &out.part_errors {
            eprintln!(
                "  - Part error: {}",
                crate::output::escape_terminal_text(err)
            );
        }
        for f in &out.security_audit.findings {
            if f.kind == wordx_review::SecurityThreatKind::OleEmbedding {
                continue;
            }
            let tgt = f
                .target
                .as_deref()
                .map(|t| format!(" (target='{}')", crate::output::escape_terminal_text(t)))
                .unwrap_or_default();
            eprintln!(
                "  - Security threat [{:?}] {}{}: {}",
                f.kind,
                crate::output::escape_terminal_text(&f.part),
                tgt,
                crate::output::escape_terminal_text(&f.detail)
            );
        }
        for w in &out.zotero_track_changes_hazards {
            let loc = w
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            eprintln!(
                "  - [WARNING] Zotero Track Changes hazard at field {} ({loc}, cid={:?}): {} | {}",
                w.field_index,
                w.citation_id
                    .as_deref()
                    .map(crate::output::escape_terminal_text),
                crate::output::escape_terminal_text(&w.reason),
                crate::output::escape_terminal_text(&w.snippet)
            );
        }
        for w in &out.warnings {
            eprintln!(
                "  - [WARNING] {}",
                crate::output::escape_terminal_text(&w.message)
            );
        }
    }

    if ok {
        Ok(())
    } else {
        Err(VALIDATION_FAIL_MARKER.to_string())
    }
}

fn lint_part_names_for_profile(profile: LintProfile) -> &'static [&'static str] {
    if profile == LintProfile::Submission {
        &[
            "word/document.xml",
            "word/styles.xml",
            "word/numbering.xml",
            "word/settings.xml",
            "docProps/custom.xml",
            "word/fontTable.xml",
            "word/_rels/fontTable.xml.rels",
            "docProps/core.xml",
            "docProps/app.xml",
            "word/comments.xml",
            "word/commentsExtended.xml",
        ]
    } else {
        &[
            "word/document.xml",
            "word/styles.xml",
            "word/numbering.xml",
            "word/settings.xml",
            "docProps/custom.xml",
            "word/fontTable.xml",
            "word/_rels/fontTable.xml.rels",
        ]
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_lint_issues_from_parts(
    pkg_parts: &[String],
    doc_xml: &str,
    idx: &DocumentIndex,
    styles_xml: Option<&str>,
    numbering_xml: Option<&str>,
    settings_xml: Option<&str>,
    custom_xml: Option<&str>,
    font_table_xml: Option<&str>,
    font_table_rels_xml: Option<&str>,
    core_xml: Option<&str>,
    app_xml: Option<&str>,
    comments_xml: Option<&str>,
    comments_ext_xml: Option<&str>,
    profile: LintProfile,
) -> Vec<LintIssue> {
    let styles_cache = wordx_review::lint::StylesLintCache::parse(styles_xml);
    let scan = wordx_review::lint::LintXmlScan::scan(doc_xml, idx, &styles_cache, profile);

    let mut issues = wordx_review::lint::lint_document_with_scan(
        doc_xml,
        numbering_xml,
        settings_xml,
        idx,
        &styles_cache,
        &scan,
        profile,
    );
    issues.extend(
        wordx_review::lint::lint_word_windows_refusal_parts_with_scan(
            pkg_parts,
            settings_xml,
            numbering_xml,
            custom_xml,
            &[],
            false,
            &scan,
        ),
    );
    issues.extend(wordx_review::lint::lint_font_table_parts_with_scan(
        font_table_xml,
        font_table_rels_xml,
        &styles_cache,
        &scan,
        pkg_parts,
        profile,
    ));

    if profile == LintProfile::Submission {
        issues.extend(lint_submission_package_parts(
            doc_xml,
            idx,
            core_xml,
            app_xml,
            comments_xml,
            comments_ext_xml,
        ));
    }

    for h in detect_zotero_track_changes_hazards(doc_xml, idx) {
        issues.push(LintIssue {
            code: "ZOTERO_TRACK_HAZARD".to_string(),
            severity: LintSeverity::Warning,
            para_idx: h.para_idx,
            message: format!(
                "Zotero field {} (cid={:?}): {}",
                h.field_index, h.citation_id, h.reason
            ),
            snippet: h.snippet,
        });
    }

    issues
}

pub fn build_lint_issues_with_predecoded(
    pkg: &DocxPackage,
    profile: LintProfile,
    pkg_parts: &[String],
    doc_xml: &str,
    idx: &DocumentIndex,
    predecoded_parts: &BTreeMap<String, String>,
    decode_errors: &BTreeMap<String, String>,
) -> Result<Vec<LintIssue>, String> {
    let mut missing_parts: Vec<&str> = Vec::new();
    for &part in lint_part_names_for_profile(profile) {
        if part == "word/document.xml" {
            continue;
        }
        if let Some(err) = decode_errors.get(part) {
            return Err(err.clone());
        }
        if !predecoded_parts.contains_key(part) && pkg.has_part(part) {
            missing_parts.push(part);
        }
    }

    let extra_batch = if missing_parts.is_empty() {
        BTreeMap::new()
    } else {
        pkg.read_parts_batch_strings(&missing_parts)
            .map_err(|e| e.to_string())?
    };
    let get_part = |name: &str| -> Option<&str> {
        predecoded_parts
            .get(name)
            .or_else(|| extra_batch.get(name))
            .map(String::as_str)
    };

    Ok(collect_lint_issues_from_parts(
        pkg_parts,
        doc_xml,
        idx,
        get_part("word/styles.xml"),
        get_part("word/numbering.xml"),
        get_part("word/settings.xml"),
        get_part("docProps/custom.xml"),
        get_part("word/fontTable.xml"),
        get_part("word/_rels/fontTable.xml.rels"),
        get_part("docProps/core.xml"),
        get_part("docProps/app.xml"),
        get_part("word/comments.xml"),
        get_part("word/commentsExtended.xml"),
        profile,
    ))
}

fn build_lint_issues_with_context(
    pkg: &DocxPackage,
    profile: LintProfile,
) -> Result<(Vec<LintIssue>, String, Option<String>, DocumentIndex), String> {
    let part_names = lint_part_names_for_profile(profile);
    let mut batch = pkg
        .read_parts_batch_strings(part_names)
        .map_err(|e| e.to_string())?;
    let doc_xml = batch
        .remove("word/document.xml")
        .ok_or_else(|| "missing required OOXML part: word/document.xml".to_string())?;
    let styles_xml = batch.remove("word/styles.xml");
    let idx = parse_doc_index_counted(&doc_xml)?;
    let pkg_parts = pkg.part_names();
    let issues = collect_lint_issues_from_parts(
        &pkg_parts,
        &doc_xml,
        &idx,
        styles_xml.as_deref(),
        batch.get("word/numbering.xml").map(String::as_str),
        batch.get("word/settings.xml").map(String::as_str),
        batch.get("docProps/custom.xml").map(String::as_str),
        batch.get("word/fontTable.xml").map(String::as_str),
        batch
            .get("word/_rels/fontTable.xml.rels")
            .map(String::as_str),
        batch.get("docProps/core.xml").map(String::as_str),
        batch.get("docProps/app.xml").map(String::as_str),
        batch.get("word/comments.xml").map(String::as_str),
        batch.get("word/commentsExtended.xml").map(String::as_str),
        profile,
    );
    Ok((issues, doc_xml, styles_xml, idx))
}

#[cfg(test)]
pub fn build_lint_issues(
    pkg: &DocxPackage,
    profile: LintProfile,
) -> Result<Vec<LintIssue>, String> {
    build_lint_issues_with_context(pkg, profile).map(|(issues, _, _, _)| issues)
}

pub fn template_xml_parts(pkg: &DocxPackage) -> Vec<String> {
    let mut parts = Vec::new();
    let names = pkg.part_names();
    if names.iter().any(|p| p == "word/document.xml") {
        parts.push("word/document.xml".to_string());
    }
    let mut extras: Vec<String> = names
        .into_iter()
        .filter(|p| {
            matches!(p.as_str(), "word/footnotes.xml" | "word/endnotes.xml")
                || ((p.starts_with("word/header") || p.starts_with("word/footer"))
                    && p.ends_with(".xml"))
        })
        .collect();
    extras.sort();
    parts.extend(extras);
    parts
}

pub fn apply_template_inspect(
    pkg: &DocxPackage,
    include_sdt: bool,
) -> Result<TemplateInspectReport, String> {
    apply_template_inspect_with_predecoded(pkg, include_sdt, None)
}

pub fn apply_template_inspect_with_predecoded(
    pkg: &DocxPackage,
    include_sdt: bool,
    predecoded_doc_xml: Option<&str>,
) -> Result<TemplateInspectReport, String> {
    let part_names = template_xml_parts(pkg);
    let name_refs: Vec<&str> = part_names
        .iter()
        .map(String::as_str)
        .filter(|&p| !(predecoded_doc_xml.is_some() && p == "word/document.xml"))
        .collect();
    let loaded = if name_refs.is_empty() {
        BTreeMap::new()
    } else {
        pkg.read_parts_batch_strings(&name_refs)
            .map_err(|e| e.to_string())?
    };
    let part_pairs: Vec<(&str, &str)> = part_names
        .iter()
        .filter_map(|p| {
            if p == "word/document.xml"
                && let Some(doc_xml) = predecoded_doc_xml
            {
                Some((p.as_str(), doc_xml))
            } else {
                loaded.get(p).map(|xml| (p.as_str(), xml.as_str()))
            }
        })
        .collect();
    inspect_templates_in_parts_with_opts(&part_pairs, include_sdt).map_err(|e| e.to_string())
}

pub fn apply_template_fill(
    pkg: &mut DocxPackage,
    data: &TemplateValue,
    opts: &TemplateFillOptions,
) -> Result<TemplateFillReport, String> {
    let part_names = template_xml_parts(pkg);
    let name_refs: Vec<&str> = part_names.iter().map(String::as_str).collect();
    let loaded = pkg
        .read_parts_batch_strings(&name_refs)
        .map_err(|e| e.to_string())?;
    let part_pairs: Vec<(&str, &str)> = part_names
        .iter()
        .filter_map(|p| loaded.get(p).map(|xml| (p.as_str(), xml.as_str())))
        .collect();
    let (modified, rep) =
        fill_templates_in_parts(&part_pairs, data, opts).map_err(|e| e.to_string())?;
    for (part_name, updated_xml) in modified {
        pkg.set_part_string(&part_name, &updated_xml);
    }
    Ok(rep)
}

#[derive(Debug, Serialize)]
pub struct TemplateFillCliReport {
    #[serde(flatten)]
    pub report: TemplateFillReport,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn cmd_template_inspect(path: &Path, include_sdt: bool, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let rep = apply_template_inspect(&pkg, include_sdt)?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "Scanned {} part(s): {} unique variable(s), {} occurrence(s), {} warning(s)",
            rep.parts_scanned.len(),
            rep.variables.len(),
            rep.total_placeholders,
            rep.warnings.len()
        );
        for v in &rep.variables {
            println!(
                "  - {{{{{}}}}} [{:?}, count={}, parts={}]",
                crate::output::escape_terminal_text(&v.name),
                v.kind,
                v.count,
                crate::output::escape_terminal_text(&v.parts.join(", "))
            );
        }
        for w in &rep.warnings {
            println!(
                "  [WARN] {} (p{}, {}): {}",
                crate::output::escape_terminal_text(&w.part),
                w.para_idx,
                w.kind,
                crate::output::escape_terminal_text(&w.message)
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_template_fill(
    input: &Path,
    output: Option<&Path>,
    data_path: &Path,
    strict: bool,
    rich: bool,
    track: bool,
    author: &str,
    include_sdt: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let raw_bytes = std::fs::read(data_path).map_err(|e| {
        format!(
            "failed to read template data '{}': {e}",
            data_path.display()
        )
    })?;
    let raw_data = decode_xml_bytes_to_string(&data_path.display().to_string(), raw_bytes)
        .map_err(|e| {
            format!(
                "failed to decode template data '{}': {e}",
                data_path.display()
            )
        })?;
    let data: TemplateValue = serde_json::from_str(&raw_data)
        .map_err(|e| format!("invalid template JSON '{}': {e}", data_path.display()))?;

    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let opts = TemplateFillOptions {
        strict,
        rich,
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        include_sdt,
    };
    let rep = apply_template_fill(&mut pkg, &data, &opts)?;
    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;

    let out = TemplateFillCliReport {
        report: rep,
        dry_run: save_rep.is_none(),
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };

    if json_out {
        crate::output::emit_write_json(&out, dest, out.dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let safe_parts: Vec<String> = out
            .report
            .parts_modified
            .iter()
            .map(|p| crate::output::escape_terminal_text(p).into_owned())
            .collect();
        let safe_missing: Vec<String> = out
            .report
            .missing_keys
            .iter()
            .map(|k| crate::output::escape_terminal_text(k).into_owned())
            .collect();
        println!(
            "{prefix} Filled {} placeholder(s) (cloned_rows={}, removed_rows={}, parts={:?}, missing={:?}){}",
            out.report.placeholders_replaced,
            out.report.rows_cloned,
            out.report.rows_removed,
            safe_parts,
            safe_missing,
            out.destination
                .as_deref()
                .map(|d| format!(" -> {}", crate::output::escape_terminal_text(d)))
                .unwrap_or_default()
        );
    }
    Ok(())
}

/// Severity breakdown for `wordx lint --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintSummary {
    pub error: usize,
    pub warning: usize,
    pub total: usize,
}

/// Unified JSON payload emitted by `wordx lint --json`.
#[derive(Debug, Clone, Serialize)]
pub struct LintJsonReport {
    pub profile: LintProfile,
    pub summary: LintSummary,
    pub findings: Vec<LintIssue>,
}

pub fn lint_exceeds_threshold(issues: &[LintIssue], fail_on: FailOn) -> bool {
    match fail_on {
        FailOn::None => false,
        FailOn::Error => issues.iter().any(|i| i.severity == LintSeverity::Error),
        FailOn::Warning => !issues.is_empty(),
    }
}

pub fn cmd_lint_with_scope(
    path: &Path,
    profile: LintProfile,
    fail_on: FailOn,
    range: Option<&str>,
    scope: &ScopeQuery,
    include_doc_issues: bool,
    json_out: bool,
) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let (mut issues, doc_xml, styles_xml, idx) = build_lint_issues_with_context(&pkg, profile)?;

    if !scope.is_empty() || range.is_some() {
        let mut allowed_vec = scope
            .resolve(&doc_xml, styles_xml.as_deref(), &idx)
            .map_err(|e| e.to_string())?;
        if let Some(r) = range {
            let (rs, re_excl) = parse_range(Some(r), idx.paragraphs.len())?;
            allowed_vec.retain(|&i| i >= rs && i < re_excl);
        }
        let allowed: BTreeSet<usize> = allowed_vec.into_iter().collect();
        issues.retain(|issue| match issue.para_idx {
            Some(p) => allowed.contains(&p),
            None => include_doc_issues,
        });
    }

    let errs = issues
        .iter()
        .filter(|i| i.severity == LintSeverity::Error)
        .count();
    let warns = issues.len().saturating_sub(errs);

    if json_out {
        let report = LintJsonReport {
            profile,
            summary: LintSummary {
                error: errs,
                warning: warns,
                total: issues.len(),
            },
            findings: issues.clone(),
        };
        let json = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
        if !crate::output::write_stdout_line(&json)
            .map_err(|e| format!("stdout write error: {e}"))?
        {
            return Ok(());
        }
    } else if issues.is_empty() {
        if !crate::output::write_stdout_line(&format!(
            "[OK] No lint issues found under {:?} profile.",
            profile
        ))
        .map_err(|e| format!("stdout write error: {e}"))?
        {
            return Ok(());
        }
    } else {
        if !crate::output::write_stdout_line(&format!(
            "Found {} lint issue(s) under {:?} profile:",
            issues.len(),
            profile
        ))
        .map_err(|e| format!("stdout write error: {e}"))?
        {
            return Ok(());
        }
        for issue in &issues {
            let loc = issue
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            let line = format!(
                "  [{:?}] {} ({loc}): {} | {}",
                issue.severity,
                crate::output::escape_terminal_text(&issue.code),
                crate::output::escape_terminal_text(&issue.message),
                crate::output::escape_terminal_text(&issue.snippet)
            );
            if !crate::output::write_stdout_line(&line)
                .map_err(|e| format!("stdout write error: {e}"))?
            {
                return Ok(());
            }
        }
    }

    if lint_exceeds_threshold(&issues, fail_on) {
        let errs = issues
            .iter()
            .filter(|i| i.severity == LintSeverity::Error)
            .count();
        let warns = issues.len().saturating_sub(errs);
        Err(format!(
            "{LINT_THRESHOLD_PREFIX} ({fail_on:?}): {errs} error(s), {warns} warning(s)"
        ))
    } else {
        Ok(())
    }
}

fn normalize_slash_path(p: &Path) -> String {
    let raw = p.to_string_lossy().replace('\\', "/");
    raw.strip_prefix("./").unwrap_or(&raw).to_string()
}

fn glob_to_regex(pattern: &str) -> Result<Regex, String> {
    let norm = pattern.replace('\\', "/");
    let norm = norm.strip_prefix("./").unwrap_or(&norm);
    let chars: Vec<char> = norm.chars().collect();
    let mut re = String::from("^");
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '*' {
            if i + 1 < chars.len() && chars[i + 1] == '*' {
                if i + 2 < chars.len() && chars[i + 2] == '/' {
                    re.push_str("(?:.*/)?");
                    i += 3;
                } else {
                    re.push_str(".*");
                    i += 2;
                }
            } else {
                re.push_str("[^/]*");
                i += 1;
            }
        } else if chars[i] == '?' {
            re.push_str("[^/]");
            i += 1;
        } else {
            let mut buf = [0u8; 4];
            let s = chars[i].encode_utf8(&mut buf);
            re.push_str(&regex::escape(s));
            i += 1;
        }
    }
    re.push('$');
    Regex::new(&re).map_err(|e| format!("invalid glob pattern '{pattern}': {e}"))
}

fn glob_base_dir(pattern: &str) -> PathBuf {
    let norm = pattern.replace('\\', "/");
    let norm = norm.strip_prefix("./").unwrap_or(&norm);
    let mut prefix_parts = Vec::new();
    for seg in norm.split('/') {
        if seg.contains('*') || seg.contains('?') {
            break;
        }
        prefix_parts.push(seg);
    }
    if prefix_parts.is_empty() {
        PathBuf::from(".")
    } else if prefix_parts == [""] {
        PathBuf::from("/")
    } else {
        PathBuf::from(prefix_parts.join("/"))
    }
}

pub(crate) fn is_non_lock_docx(path: &Path) -> bool {
    let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if fname.starts_with("~$") {
        return false;
    }
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("docx"))
}

fn collect_docx_in_dir(root: &Path, recursive: bool) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir)
            .map_err(|e| format!("failed reading directory '{}': {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| {
                format!("failed reading directory entry in '{}': {e}", dir.display())
            })?;
            let path = entry.path();
            if path.is_dir() {
                if recursive {
                    stack.push(path);
                }
            } else if path.is_file() && is_non_lock_docx(&path) {
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}

pub fn resolve_check_dir_targets(target: &str, recursive: bool) -> Result<Vec<PathBuf>, String> {
    if target.contains('*') || target.contains('?') {
        let base = glob_base_dir(target);
        if !base.exists() {
            return Err(format!(
                "glob base directory does not exist: {}",
                base.display()
            ));
        }
        let re = glob_to_regex(target)?;
        let need_recursive = recursive || target.contains("**");
        let candidates = collect_docx_in_dir(&base, need_recursive)?;
        let mut matched: Vec<PathBuf> = candidates
            .into_iter()
            .filter(|p| re.is_match(&normalize_slash_path(p)))
            .collect();
        matched.sort();
        return Ok(matched);
    }

    let p = Path::new(target);
    if !p.exists() {
        return Err(format!("path does not exist: {}", p.display()));
    }
    if p.is_file() {
        if is_non_lock_docx(p) {
            return Ok(vec![p.to_path_buf()]);
        }
        return Ok(Vec::new());
    }
    collect_docx_in_dir(p, recursive)
}

fn check_single_docx_bounded(
    file_path: &Path,
    profile: LintProfile,
    fail_on: FailOn,
    strict: bool,
) -> CheckDirFileResult {
    let path_str = file_path.display().to_string();
    let pkg = match open_docx_counted(file_path) {
        Ok(p) => p,
        Err(err) => {
            return CheckDirFileResult {
                path: path_str,
                status: "runtime_error".to_string(),
                validate_ok: false,
                validate_errors: 0,
                validate_warnings: 0,
                lint_errors: 0,
                lint_warnings: 0,
                error: Some(err),
            };
        }
    };
    let artifacts = match build_validate_report_from_pkg(&pkg) {
        Ok(a) => a,
        Err(err) => {
            return CheckDirFileResult {
                path: path_str,
                status: "runtime_error".to_string(),
                validate_ok: false,
                validate_errors: 0,
                validate_warnings: 0,
                lint_errors: 0,
                lint_warnings: 0,
                error: Some(err),
            };
        }
    };

    let val = &artifacts.report;
    let extra_part_errors = val
        .part_errors
        .iter()
        .filter(|e| {
            !e.starts_with("duplicate ZIP entry '")
                && !e.starts_with("duplicate wp:docPr id='")
                && !e.starts_with("word/footnotes.xml: citation field ")
                && !e.starts_with("word/endnotes.xml: citation field ")
        })
        .count();
    let validate_errors = usize::from(!val.ignorable_ok)
        + val.citation_report.errors.len()
        + val.broken_hyperlinks.len()
        + val.bookmark_errors.len()
        + extra_part_errors
        + val.duplicate_zip_entries.len()
        + val.duplicate_docpr_ids.len()
        + val
            .security_audit
            .findings
            .iter()
            .filter(|f| f.kind != wordx_review::SecurityThreatKind::OleEmbedding)
            .count();
    let validate_warnings = val.warnings.len() + val.zotero_track_changes_hazards.len();
    let validate_ok = val.ok && (!strict || validate_warnings == 0);

    let issues = match build_lint_issues_with_predecoded(
        &pkg,
        profile,
        &artifacts.part_names,
        &artifacts.doc_xml,
        &artifacts.idx,
        &artifacts.decoded_parts,
        &artifacts.decode_errors,
    ) {
        Ok(i) => i,
        Err(err) => {
            return CheckDirFileResult {
                path: path_str,
                status: "runtime_error".to_string(),
                validate_ok,
                validate_errors,
                validate_warnings,
                lint_errors: 0,
                lint_warnings: 0,
                error: Some(err),
            };
        }
    };
    drop(artifacts);
    drop(pkg);

    let lint_errors = issues
        .iter()
        .filter(|i| i.severity == LintSeverity::Error)
        .count();
    let lint_warnings = issues
        .iter()
        .filter(|i| i.severity == LintSeverity::Warning)
        .count();
    let lint_failed = lint_exceeds_threshold(&issues, fail_on);
    let passed = validate_ok && !lint_failed;

    CheckDirFileResult {
        path: path_str,
        status: if passed { "passed" } else { "failed" }.to_string(),
        validate_ok,
        validate_errors,
        validate_warnings,
        lint_errors,
        lint_warnings,
        error: None,
    }
}

pub fn run_check_dir_report(
    target: &str,
    profile: LintProfile,
    fail_on: FailOn,
    recursive: bool,
    strict: bool,
) -> Result<CheckDirReport, String> {
    let paths = resolve_check_dir_targets(target, recursive)?;
    let mut files = Vec::with_capacity(paths.len());
    let mut passed_files = 0usize;
    let mut failed_files = 0usize;
    let mut runtime_error_files = 0usize;

    for p in &paths {
        let res = check_single_docx_bounded(p, profile, fail_on, strict);
        match res.status.as_str() {
            "passed" => passed_files += 1,
            "failed" => failed_files += 1,
            _ => runtime_error_files += 1,
        }
        files.push(res);
    }

    Ok(CheckDirReport {
        target: target.to_string(),
        profile,
        fail_on,
        recursive,
        strict,
        total_files: files.len(),
        passed_files,
        failed_files,
        runtime_error_files,
        files,
    })
}

pub fn cmd_check_dir(
    target: &str,
    profile: LintProfile,
    fail_on: FailOn,
    recursive: bool,
    strict: bool,
    json_out: bool,
) -> Result<(), String> {
    let rep = run_check_dir_report(target, profile, fail_on, recursive, strict)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "Checked {} .docx file(s) under '{}' (profile={:?}, fail_on={:?}): {} passed, {} failed, {} runtime_error.",
            rep.total_files,
            crate::output::escape_terminal_text(&rep.target),
            rep.profile,
            rep.fail_on,
            rep.passed_files,
            rep.failed_files,
            rep.runtime_error_files
        );
        for f in &rep.files {
            let p_disp = crate::output::escape_terminal_text(&f.path);
            if let Some(err) = &f.error {
                eprintln!(
                    "  [ERROR] {p_disp}: {}",
                    crate::output::escape_terminal_text(err)
                );
            } else if f.status != "passed" {
                println!(
                    "  [FAIL] {p_disp} (validate_ok={}, val_err={}, val_warn={}, lint_err={}, lint_warn={})",
                    f.validate_ok,
                    f.validate_errors,
                    f.validate_warnings,
                    f.lint_errors,
                    f.lint_warnings
                );
            } else {
                println!("  [OK] {p_disp} (lint_warn={})", f.lint_warnings);
            }
        }
    }

    if rep.runtime_error_files > 0 {
        Err(format!(
            "check-dir encountered {} runtime/parse error(s)",
            rep.runtime_error_files
        ))
    } else if rep.failed_files > 0 {
        Err(format!(
            "{CHECK_DIR_FAIL_PREFIX}: {} file(s) failed",
            rep.failed_files
        ))
    } else {
        Ok(())
    }
}

pub fn cmd_comments_list(path: &Path, unresolved_only: bool, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let mut items = if pkg.has_part("word/comments.xml") {
        let batch = pkg
            .read_parts_batch_strings(&[
                "word/comments.xml",
                "word/document.xml",
                "word/commentsExtended.xml",
            ])
            .map_err(|e| e.to_string())?;
        let xml = batch
            .get("word/comments.xml")
            .ok_or_else(|| "missing required OOXML part: word/comments.xml".to_string())?;
        let doc_xml = batch
            .get("word/document.xml")
            .ok_or_else(|| "missing required OOXML part: word/document.xml".to_string())?;
        parse_comments_full(
            xml,
            doc_xml,
            batch.get("word/commentsExtended.xml").map(String::as_str),
        )
        .map_err(|e| e.to_string())?
    } else {
        Vec::new()
    };

    if unresolved_only {
        items.retain(|c| !c.resolved);
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&items).map_err(|e| e.to_string())?
        );
    } else if items.is_empty() {
        println!("No comments found.");
    } else {
        for c in items {
            let loc = c
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            let status = if c.resolved { "resolved" } else { "open" };
            let parent_note = c
                .parent_id
                .as_deref()
                .map(|pid| format!(" -> reply_to:#{}", crate::output::escape_terminal_text(pid)))
                .unwrap_or_default();
            let anchor_preview = c
                .anchored_text
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|s| format!(" | anchor: \"{}\"", crate::output::escape_terminal_text(s)))
                .unwrap_or_default();
            println!(
                "[#{} ({status}{parent_note}) | {} | {} | {}{}] {}",
                crate::output::escape_terminal_text(&c.id),
                loc,
                crate::output::escape_terminal_text(&c.author),
                crate::output::escape_terminal_text(&c.date),
                anchor_preview,
                crate::output::escape_terminal_multiline(&c.text)
            );
        }
    }
    Ok(())
}

pub fn detect_package_citations(pkg: &DocxPackage) -> Result<Vec<DetectedCitation>, String> {
    detect_package_citations_with_predecoded(pkg, None)
}

pub fn detect_package_citations_with_predecoded(
    pkg: &DocxPackage,
    predecoded_doc: Option<(&str, &DocumentIndex)>,
) -> Result<Vec<DetectedCitation>, String> {
    let mut to_read: Vec<&str> = Vec::with_capacity(3);
    if predecoded_doc.is_none() && pkg.has_part("word/document.xml") {
        to_read.push("word/document.xml");
    }
    for secondary in ["word/footnotes.xml", "word/endnotes.xml"] {
        if pkg.has_part(secondary) {
            to_read.push(secondary);
        }
    }
    let batch = if to_read.is_empty() {
        BTreeMap::new()
    } else {
        pkg.read_parts_batch_strings(&to_read)
            .map_err(|e| e.to_string())?
    };
    let mut out = Vec::new();
    for part_name in [
        "word/document.xml",
        "word/footnotes.xml",
        "word/endnotes.xml",
    ] {
        if part_name == "word/document.xml"
            && let Some((doc_xml, doc_idx)) = predecoded_doc
        {
            if pkg.has_part("word/document.xml") {
                out.extend(detect_citations_in_part(part_name, doc_xml, doc_idx));
            }
            continue;
        }
        let Some(xml) = batch.get(part_name) else {
            continue;
        };
        let idx = if part_name == "word/document.xml" {
            parse_doc_index_counted(xml)?
        } else {
            parse_part_index_counted(part_name, xml)?
        };
        out.extend(detect_citations_in_part(part_name, xml, &idx));
    }
    Ok(out)
}

pub fn cmd_cite_list(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let cites = detect_package_citations(&pkg)?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&cites).map_err(|e| e.to_string())?
        );
    } else {
        println!("Detected {} citation/bibliography entries:", cites.len());
        for c in cites {
            let p = c
                .para_idx
                .map(|i| format!("p{i}"))
                .unwrap_or_else(|| "p?".to_string());
            let prefix = match c.part.as_deref() {
                Some("word/document.xml") | None => p,
                Some(part) => format!("{part}:{p}"),
            };
            println!(
                "  {}: {}",
                crate::output::escape_terminal_text(&prefix),
                crate::output::escape_terminal_text(&c.compact_marker())
            );
        }
    }
    Ok(())
}

pub fn parse_unlink_scope(kinds_raw: &str) -> Result<UnlinkScope, String> {
    match kinds_raw.trim().to_ascii_lowercase().as_str() {
        "all" => Ok(UnlinkScope::All),
        "zotero" => Ok(UnlinkScope::Zotero),
        "endnote" => Ok(UnlinkScope::EndNote),
        "mendeley" => Ok(UnlinkScope::Mendeley),
        "noteexpress" => Ok(UnlinkScope::NoteExpress),
        other => Err(format!(
            "unsupported unlink scope '{other}'; expected all|zotero|endnote|mendeley|noteexpress"
        )),
    }
}

pub fn apply_cite_unlink(
    pkg: &mut DocxPackage,
    scope: UnlinkScope,
) -> Result<UnlinkFullReport, String> {
    let batch = pkg
        .read_parts_batch_strings(&[
            "word/document.xml",
            "word/footnotes.xml",
            "word/endnotes.xml",
        ])
        .map_err(|e| e.to_string())?;
    let mut total = UnlinkFullReport::default();
    for part_name in [
        "word/document.xml",
        "word/footnotes.xml",
        "word/endnotes.xml",
    ] {
        let Some(xml) = batch.get(part_name) else {
            continue;
        };
        let idx = DocumentIndex::parse(xml).map_err(|e| e.to_string())?;
        let (updated_xml, rep) =
            unlink_citations_full(xml, &idx, scope).map_err(|e| e.to_string())?;
        if rep.fields_unlinked + rep.sdt_unlinked + rep.bookmarks_unlinked > 0 {
            pkg.set_part_string(part_name, &updated_xml);
        }
        total.fields_unlinked += rep.fields_unlinked;
        total.sdt_unlinked += rep.sdt_unlinked;
        total.bookmarks_unlinked += rep.bookmarks_unlinked;
    }
    if matches!(scope, UnlinkScope::Zotero | UnlinkScope::All)
        && pkg.has_part("docProps/custom.xml")
    {
        let custom_xml = pkg
            .read_part_string("docProps/custom.xml")
            .map_err(|e| e.to_string())?;
        let (updated_custom, removed) =
            remove_zotero_prefs(&custom_xml).map_err(|e| e.to_string())?;
        if removed > 0 {
            pkg.set_part_string("docProps/custom.xml", &updated_custom);
            total.prefs_removed = removed;
        }
    }
    Ok(total)
}

pub fn cmd_cite_unlink_with_opts(
    input: &Path,
    output: &Path,
    kinds_raw: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let scope = parse_unlink_scope(kinds_raw)?;
    let has_if_match = commit.expected_sha256.is_some();
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_cite_unlink(&mut pkg, scope)?;
    let total_changed =
        rep.fields_unlinked + rep.sdt_unlinked + rep.bookmarks_unlinked + rep.prefs_removed;
    let zero_touch = total_changed == 0 && is_same_target_path(input, output) && !has_if_match;

    let save_rep = if zero_touch {
        None
    } else {
        commit_package(&mut pkg, input, output, false, commit)?
    };

    if json_out {
        #[derive(Serialize)]
        struct CiteUnlinkCliReport<'a> {
            fields_unlinked: usize,
            sdt_unlinked: usize,
            bookmarks_unlinked: usize,
            prefs_removed: usize,
            dry_run: bool,
            destination: Option<String>,
            kinds: &'a str,
        }
        let out = CiteUnlinkCliReport {
            fields_unlinked: rep.fields_unlinked,
            sdt_unlinked: rep.sdt_unlinked,
            bookmarks_unlinked: rep.bookmarks_unlinked,
            prefs_removed: rep.prefs_removed,
            dry_run,
            destination: save_rep
                .as_ref()
                .map(|r| r.destination.display().to_string()),
            kinds: kinds_raw.trim(),
        };
        crate::output::emit_write_json(&out, output, dry_run, save_rep.as_ref())?;
    } else if zero_touch {
        println!(
            "[OK] No citation fields, Zotero bookmarks, or Zotero preferences to unlink (zero-touch)."
        );
    } else if let Some(save_rep) = save_rep {
        println!(
            "[OK] Unlinked {} field(s), {} SDT control(s), {} Zotero bookmark(s), removed {} Zotero pref(s) -> {} (raw-copied {} untouched entries, rewrote {})",
            rep.fields_unlinked,
            rep.sdt_unlinked,
            rep.bookmarks_unlinked,
            rep.prefs_removed,
            crate::output::escape_output_path(&save_rep.destination),
            save_rep.raw_copied_entries,
            save_rep.rewritten_entries
        );
    } else {
        println!(
            "[DRY-RUN] Would unlink {} field(s), {} SDT control(s), {} Zotero bookmark(s), remove {} Zotero pref(s).",
            rep.fields_unlinked, rep.sdt_unlinked, rep.bookmarks_unlinked, rep.prefs_removed
        );
    }
    Ok(())
}

pub fn cmd_math_render_with_mode(
    latex: &str,
    display_override: Option<bool>,
) -> Result<(), String> {
    let (clean_latex, delim_display) =
        wordx_omml::strip_outer_math_delimiters(latex).map_err(|e| e.to_string())?;
    let eff_display = display_override.or(delim_display).unwrap_or(false);
    let omml = compile_latex_to_omml(clean_latex, eff_display).map_err(|e| e.to_string())?;
    let issues = lint_omml(&omml);
    if let Some(fatal) = issues
        .iter()
        .find(|i| i.code == "OMML002" || i.code == "OMML003")
    {
        return Err(format!("generated OMML failed lint: {}", fatal.message));
    }
    println!("{omml}");
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocateReport {
    pub para_index: Option<usize>,
    pub query: String,
    pub found: bool,
    pub page: Option<i32>,
    pub line: Option<i32>,
}

/// Extracts the leading sufficiently unique non-OMML, non-field literal prose span from
/// `<w:p>` XML for live Word Find, falling back to the earliest longest
/// segment when no leading segment meets the uniqueness threshold.
///
/// Never emits `$...$` / `$$...$$` OMML representations or `[CITE:...]`/`[fn...]` wrappers.
pub fn extract_locate_needle(para_xml: &str) -> Option<String> {
    let segments = extract_locate_segments(para_xml);
    let best = select_preferred_locate_segment(&segments)?;

    const MAX_NEEDLE_CHARS: usize = 64;
    Some(truncate_locate_needle(best, MAX_NEEDLE_CHARS))
}

fn extract_locate_segments(para_xml: &str) -> Vec<String> {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut segments: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut ppr_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut math_depth = 0usize;
    let mut del_depth = 0usize;
    let mut drawing_depth = 0usize;
    let mut fld_simple_depth = 0usize;
    let mut field_depth = 0usize;
    let mut in_wt = false;

    let flush_segment = |cur: &mut String, out: &mut Vec<String>| {
        let collapsed: String = cur.split_whitespace().collect::<Vec<_>>().join(" ");
        cur.clear();
        if !collapsed.is_empty() {
            out.push(collapsed);
        }
    };

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                match qn.as_ref() {
                    "mc:Fallback" => fallback_depth += 1,
                    "w:pPr" if fallback_depth == 0 => ppr_depth += 1,
                    "w:txbxContent" if fallback_depth == 0 => {
                        flush_segment(&mut current, &mut segments);
                        txbx_depth += 1;
                    }
                    "m:oMath" | "m:oMathPara"
                        if fallback_depth == 0 && ppr_depth == 0 && txbx_depth == 0 =>
                    {
                        flush_segment(&mut current, &mut segments);
                        math_depth += 1;
                    }
                    "w:del" | "w:moveFrom"
                        if fallback_depth == 0 && ppr_depth == 0 && txbx_depth == 0 =>
                    {
                        flush_segment(&mut current, &mut segments);
                        del_depth += 1;
                    }
                    "w:drawing" | "w:pict" | "w:object"
                        if fallback_depth == 0 && ppr_depth == 0 && txbx_depth == 0 =>
                    {
                        flush_segment(&mut current, &mut segments);
                        drawing_depth += 1;
                    }
                    "w:fldSimple" if fallback_depth == 0 && ppr_depth == 0 && txbx_depth == 0 => {
                        flush_segment(&mut current, &mut segments);
                        fld_simple_depth += 1;
                    }
                    "w:fldChar"
                        if fallback_depth == 0
                            && ppr_depth == 0
                            && txbx_depth == 0
                            && math_depth == 0
                            && del_depth == 0
                            && drawing_depth == 0
                            && fld_simple_depth == 0 =>
                    {
                        for a in e.attributes().flatten() {
                            if a.key.as_ref() == "w:fldCharType" {
                                match decode_attr_lossy(&a).as_str() {
                                    "begin" => {
                                        flush_segment(&mut current, &mut segments);
                                        field_depth += 1;
                                    }
                                    "end" => {
                                        field_depth = field_depth.saturating_sub(1);
                                        flush_segment(&mut current, &mut segments);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    "w:t"
                        if fallback_depth == 0
                            && ppr_depth == 0
                            && txbx_depth == 0
                            && math_depth == 0
                            && del_depth == 0
                            && drawing_depth == 0
                            && fld_simple_depth == 0
                            && field_depth == 0 =>
                    {
                        in_wt = true;
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                let qn = e.name();
                if fallback_depth > 0
                    || ppr_depth > 0
                    || txbx_depth > 0
                    || math_depth > 0
                    || del_depth > 0
                    || drawing_depth > 0
                    || fld_simple_depth > 0
                {
                    continue;
                }
                match qn.as_ref() {
                    "w:fldChar" => {
                        for a in e.attributes().flatten() {
                            if a.key.as_ref() == "w:fldCharType" {
                                match decode_attr_lossy(&a).as_str() {
                                    "begin" => {
                                        flush_segment(&mut current, &mut segments);
                                        field_depth += 1;
                                    }
                                    "end" => {
                                        field_depth = field_depth.saturating_sub(1);
                                        flush_segment(&mut current, &mut segments);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    "w:noBreakHyphen" if field_depth == 0 => {
                        current.push('\u{2011}');
                    }
                    "w:br" | "w:cr" | "w:tab" | "w:sym" | "w:drawing" | "w:pict" | "w:object"
                    | "m:oMath" | "m:oMathPara" | "w:fldSimple"
                        if field_depth == 0 =>
                    {
                        flush_segment(&mut current, &mut segments);
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(ref e)) if in_wt => {
                current.push_str(e.xml10_content().as_ref());
            }
            Ok(Event::GeneralRef(ref e)) if in_wt => {
                if let Ok(decoded) = wordx_span::decode_general_ref(e) {
                    current.push_str(&decoded);
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                match qn.as_ref() {
                    "mc:Fallback" => fallback_depth = fallback_depth.saturating_sub(1),
                    "w:pPr" if fallback_depth == 0 => ppr_depth = ppr_depth.saturating_sub(1),
                    "w:txbxContent" if fallback_depth == 0 => {
                        txbx_depth = txbx_depth.saturating_sub(1);
                    }
                    "m:oMath" | "m:oMathPara"
                        if fallback_depth == 0 && ppr_depth == 0 && txbx_depth == 0 =>
                    {
                        math_depth = math_depth.saturating_sub(1);
                    }
                    "w:del" | "w:moveFrom"
                        if fallback_depth == 0 && ppr_depth == 0 && txbx_depth == 0 =>
                    {
                        del_depth = del_depth.saturating_sub(1);
                    }
                    "w:drawing" | "w:pict" | "w:object"
                        if fallback_depth == 0 && ppr_depth == 0 && txbx_depth == 0 =>
                    {
                        drawing_depth = drawing_depth.saturating_sub(1);
                    }
                    "w:fldSimple" if fallback_depth == 0 && ppr_depth == 0 && txbx_depth == 0 => {
                        fld_simple_depth = fld_simple_depth.saturating_sub(1);
                    }
                    "w:t" => in_wt = false,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    flush_segment(&mut current, &mut segments);
    segments
}

fn is_sufficiently_unique_locate_segment(s: &str) -> bool {
    let char_count = s.chars().count();
    let word_count = s.split_whitespace().count();
    let non_ascii_alnum = s
        .chars()
        .filter(|c| !c.is_ascii() && c.is_alphanumeric())
        .count();
    non_ascii_alnum >= 8
        || (char_count >= 18 && word_count >= 3)
        || (char_count >= 24 && word_count >= 2)
}

fn select_preferred_locate_segment(segments: &[String]) -> Option<&str> {
    if let Some(first_unique) = segments
        .iter()
        .find(|s| is_sufficiently_unique_locate_segment(s))
    {
        return Some(first_unique.as_str());
    }
    segments
        .iter()
        .enumerate()
        .max_by(|(ia, a), (ib, b)| {
            a.chars()
                .count()
                .cmp(&b.chars().count())
                .then_with(|| ib.cmp(ia))
        })
        .map(|(_, s)| s.as_str())
}

fn truncate_locate_needle(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let truncated: String = text.chars().take(max_chars).collect();
    if let Some(ws_pos) = truncated.rfind(char::is_whitespace) {
        let candidate = truncated[..ws_pos].trim_end();
        if candidate.chars().count() >= 12 {
            return candidate.to_string();
        }
    }
    truncated.trim_end().to_string()
}

fn normalize_locate_match_text(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn para_matches_locate_query(para_xml: &str, final_text: &str, query_norm: &str) -> bool {
    if query_norm.is_empty() {
        return false;
    }
    if normalize_locate_match_text(final_text).contains(query_norm) {
        return true;
    }
    extract_locate_segments(para_xml)
        .iter()
        .any(|seg| normalize_locate_match_text(seg).contains(query_norm))
}

fn slice_from_case_insensitive_match<'a>(seg: &'a str, query_norm: &str) -> Option<&'a str> {
    if query_norm.is_empty() {
        return None;
    }
    let query_chars: Vec<char> = query_norm.chars().collect();
    for (byte_idx, _) in seg.char_indices() {
        let mut seg_lower = seg[byte_idx..].chars().flat_map(char::to_lowercase);
        let mut matched = true;
        for &qc in &query_chars {
            if seg_lower.next() != Some(qc) {
                matched = false;
                break;
            }
        }
        if matched {
            return Some(&seg[byte_idx..]);
        }
    }
    None
}

fn first_earlier_occurrence(
    doc_xml: &str,
    idx: &DocumentIndex,
    before_para: usize,
    needle_norm: &str,
) -> Option<usize> {
    if needle_norm.is_empty() {
        return None;
    }
    (0..before_para).find(|&i| {
        let p = &idx.paragraphs[i];
        para_matches_locate_query(p.span.slice(doc_xml), &p.final_text, needle_norm)
    })
}

fn extract_unique_locate_needle_for_para(
    doc_xml: &str,
    idx: &DocumentIndex,
    pidx: usize,
) -> Option<String> {
    let para_xml = idx.paragraphs[pidx].span.slice(doc_xml);
    let default_needle = extract_locate_needle(para_xml)?;
    if first_earlier_occurrence(
        doc_xml,
        idx,
        pidx,
        &normalize_locate_match_text(&default_needle),
    )
    .is_none()
    {
        return Some(default_needle);
    }

    let segments = extract_locate_segments(para_xml);
    let preferred = select_preferred_locate_segment(&segments)?;

    const WORD_FIND_SAFE_CHARS: usize = 200;
    // Try extending the preferred leading segment up to Word Find's 200-char cap,
    // then try other sufficiently unique segments, to avoid colliding with an earlier paragraph.
    for seg in std::iter::once(preferred).chain(
        segments
            .iter()
            .map(String::as_str)
            .filter(|s| *s != preferred && is_sufficiently_unique_locate_segment(s)),
    ) {
        let seg_chars = seg.chars().count();
        for cap in [64usize, 96, 144, WORD_FIND_SAFE_CHARS] {
            let candidate = truncate_locate_needle(seg, cap);
            if first_earlier_occurrence(
                doc_xml,
                idx,
                pidx,
                &normalize_locate_match_text(&candidate),
            )
            .is_none()
            {
                return Some(candidate);
            }
            if seg_chars <= cap {
                break;
            }
        }
    }

    Some(default_needle)
}

fn resolve_scoped_query_needle(
    doc_xml: &str,
    idx: &DocumentIndex,
    pidx: usize,
    raw_query: &str,
) -> Result<String, String> {
    let query_norm = normalize_locate_match_text(raw_query);
    let Some(earlier) = first_earlier_occurrence(doc_xml, idx, pidx, &query_norm) else {
        return Ok(raw_query.to_string());
    };

    const WORD_FIND_SAFE_CHARS: usize = 200;
    let segments = extract_locate_segments(idx.paragraphs[pidx].span.slice(doc_xml));
    for seg in &segments {
        let Some(tail) = slice_from_case_insensitive_match(seg, &query_norm) else {
            continue;
        };
        let tail_chars = tail.chars().count();
        for cap in [64usize, 96, 144, WORD_FIND_SAFE_CHARS] {
            let candidate = truncate_locate_needle(tail, cap);
            let cand_norm = normalize_locate_match_text(&candidate);
            if cand_norm.starts_with(&query_norm)
                && first_earlier_occurrence(doc_xml, idx, pidx, &cand_norm).is_none()
            {
                return Ok(candidate);
            }
            if tail_chars <= cap {
                break;
            }
        }
    }

    Err(format!(
        "query \"{raw_query}\" also occurs in earlier paragraph p{earlier} before scoped paragraph p{pidx} and cannot be uniquely located from document start; add trailing context to `--query` or omit `--query` to locate p{pidx}"
    ))
}

fn resolve_locate_scope_indices(
    path: &Path,
    range: Option<&str>,
    scope: &ScopeQuery,
) -> Result<(String, DocumentIndex, Vec<usize>), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let styles_xml = if pkg.has_part("word/styles.xml") {
        Some(
            pkg.read_part_string("word/styles.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let mut indices = scope
        .resolve(&doc_xml, styles_xml.as_deref(), &idx)
        .map_err(|e| e.to_string())?;
    if let Some(r) = range {
        let (rs, re_excl) = parse_range(Some(r), idx.paragraphs.len())?;
        indices.retain(|&i| i >= rs && i < re_excl);
    }
    if indices.is_empty() {
        return Err("no paragraphs matched the locate scope".to_string());
    }
    Ok((doc_xml, idx, indices))
}

pub fn cmd_locate_with_scope_and_bridge(
    path: &Path,
    query: Option<&str>,
    range: Option<&str>,
    scope: &ScopeQuery,
    json_out: bool,
    test_bridge: Option<&dyn WordBridge>,
) -> Result<(), String> {
    let mut owned_bridge: Option<Box<dyn WordBridge>> = None;
    let bridge: &dyn WordBridge = match test_bridge {
        Some(b) => b,
        None => &**owned_bridge.insert(select_bridge(true)),
    };

    if let Some(q) = query {
        if q.trim().is_empty() {
            return Err("--query cannot be empty".to_string());
        }
        let (para_index, search_needle) = if !scope.is_empty() || range.is_some() {
            let (doc_xml, idx, resolved) = resolve_locate_scope_indices(path, range, scope)?;
            let query_norm = normalize_locate_match_text(q);
            let matching: Vec<usize> = resolved
                .iter()
                .copied()
                .filter(|&i| {
                    let p = &idx.paragraphs[i];
                    para_matches_locate_query(p.span.slice(&doc_xml), &p.final_text, &query_norm)
                })
                .collect();
            let Some(&pidx) = matching.first() else {
                let rep = LocateReport {
                    para_index: (resolved.len() == 1).then_some(resolved[0]),
                    query: q.to_string(),
                    found: false,
                    page: None,
                    line: None,
                };
                return emit_single_locate_report(&rep, json_out);
            };
            let needle = resolve_scoped_query_needle(&doc_xml, &idx, pidx, q)?;
            (Some(pidx), needle)
        } else {
            (None, q.to_string())
        };
        let res = bridge
            .locate_phrase(path, &search_needle)
            .map_err(|e| e.to_string())?;
        let rep = LocateReport {
            para_index,
            query: q.to_string(),
            found: res.is_some(),
            page: res.map(|r| r.page),
            line: res.map(|r| r.line),
        };
        return emit_single_locate_report(&rep, json_out);
    }

    if scope.is_empty() && range.is_none() {
        return Err(
            "must specify --query <text>, --para <SEL>, --range <pA..pB>, or scope filters"
                .to_string(),
        );
    }

    let (doc_xml, idx, indices) = resolve_locate_scope_indices(path, range, scope)?;

    if indices.len() == 1 {
        let pidx = indices[0];
        let needle =
            extract_unique_locate_needle_for_para(&doc_xml, &idx, pidx).ok_or_else(|| {
                format!("paragraph p{pidx} has no visible non-OMML, non-field text to locate")
            })?;
        let res = bridge
            .locate_phrase(path, &needle)
            .map_err(|e| e.to_string())?;
        let rep = LocateReport {
            para_index: Some(pidx),
            query: needle,
            found: res.is_some(),
            page: res.map(|r| r.page),
            line: res.map(|r| r.line),
        };
        return emit_single_locate_report(&rep, json_out);
    }

    let needles_per_para: Vec<(usize, Option<String>)> = indices
        .into_iter()
        .map(|pidx| {
            let n = extract_unique_locate_needle_for_para(&doc_xml, &idx, pidx);
            (pidx, n)
        })
        .collect();
    let active_queries: Vec<(usize, String)> = needles_per_para
        .iter()
        .enumerate()
        .filter_map(|(pos, (_, maybe_q))| maybe_q.as_ref().map(|q| (pos, q.clone())))
        .collect();
    if active_queries.is_empty() {
        return Err(
            "none of the matched paragraphs contain clean non-OMML, non-field text to locate"
                .to_string(),
        );
    }
    let phrase_refs: Vec<&str> = active_queries.iter().map(|(_, q)| q.as_str()).collect();
    let located = bridge
        .locate_phrases(path, &phrase_refs)
        .map_err(|e| e.to_string())?;
    if located.len() != active_queries.len() {
        return Err(format!(
            "Word locate_phrases returned {} result(s) for {} query(ies)",
            located.len(),
            active_queries.len()
        ));
    }
    let mut by_pos: HashMap<usize, Option<wordx_bridge::PageLine>> = HashMap::new();
    for ((pos, _), hit) in active_queries.iter().zip(located.into_iter()) {
        by_pos.insert(*pos, hit);
    }

    let reports: Vec<LocateReport> = needles_per_para
        .into_iter()
        .enumerate()
        .map(|(pos, (pidx, maybe_q))| match maybe_q {
            Some(q) => {
                let hit = by_pos.get(&pos).copied().flatten();
                LocateReport {
                    para_index: Some(pidx),
                    query: q,
                    found: hit.is_some(),
                    page: hit.map(|r| r.page),
                    line: hit.map(|r| r.line),
                }
            }
            None => LocateReport {
                para_index: Some(pidx),
                query: String::new(),
                found: false,
                page: None,
                line: None,
            },
        })
        .collect();

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&reports).map_err(|e| e.to_string())?
        );
    } else {
        for r in &reports {
            let ptag = r.para_index.map(|i| format!("[p{i}] ")).unwrap_or_default();
            if let (Some(page), Some(line)) = (r.page, r.line) {
                println!(
                    "{ptag}Page {page}, Line {line} (query: \"{}\")",
                    crate::output::escape_terminal_text(&r.query)
                );
            } else if r.query.is_empty() {
                println!("{ptag}Skipped (no non-OMML, non-field literal text)");
            } else {
                println!(
                    "{ptag}Not found (query: \"{}\")",
                    crate::output::escape_terminal_text(&r.query)
                );
            }
        }
    }
    Ok(())
}

fn emit_single_locate_report(rep: &LocateReport, json_out: bool) -> Result<(), String> {
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(rep).map_err(|e| e.to_string())?
        );
    } else if let (Some(page), Some(line)) = (rep.page, rep.line) {
        println!(
            "Page {}, Line {} (query: \"{}\")",
            page,
            line,
            crate::output::escape_terminal_text(&rep.query)
        );
    } else {
        println!(
            "Phrase not found in Word document (query: \"{}\").",
            crate::output::escape_terminal_text(&rep.query)
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct NewCliReport {
    pub path: String,
    pub preset: String,
    pub paper: String,
    pub bytes_written: usize,
    pub sha256_before: Option<String>,
    pub sha256_after: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown: Option<AppendMarkdownExtReport>,
}

pub fn apply_new(
    dest: &Path,
    preset_raw: &str,
    paper_raw: &str,
    title: Option<&str>,
    author: Option<&str>,
    force: bool,
) -> Result<NewCliReport, String> {
    let sha256_before = if dest.exists() {
        sha256_file_hex(dest).ok()
    } else {
        None
    };
    let preset = NewDocPreset::parse(preset_raw).map_err(|e| e.to_string())?;
    let paper = PaperPreset::parse(paper_raw).map_err(|e| e.to_string())?;
    let rep = create_new_docx(
        dest,
        &NewDocOptions {
            preset,
            paper,
            title: title.map(str::to_string),
            author: author.map(str::to_string),
            force,
        },
    )
    .map_err(|e| e.to_string())?;
    Ok(NewCliReport {
        path: rep.path.display().to_string(),
        preset: rep.preset,
        paper: rep.paper,
        bytes_written: rep.bytes_written,
        sha256_before,
        sha256_after: rep.sha256_after,
        markdown: None,
    })
}

pub fn apply_new_from_dotx(
    dest: &Path,
    dotx_path: &Path,
    clear_body: bool,
    title: Option<&str>,
    author: Option<&str>,
    force: bool,
) -> Result<NewCliReport, String> {
    if dest.exists() && !force {
        return Err(format!(
            "destination '{}' already exists (pass --force to overwrite)",
            dest.display()
        ));
    }
    let sha256_before = if dest.exists() {
        sha256_file_hex(dest).ok()
    } else {
        None
    };
    let rep = instantiate_from_dotx(
        dotx_path,
        dest,
        &DotxInstantiateOpts {
            clear_body,
            title: title.map(str::to_string),
            author: author.map(str::to_string),
        },
    )
    .map_err(|e| e.to_string())?;
    Ok(NewCliReport {
        path: rep.path.display().to_string(),
        preset: rep.preset,
        paper: rep.paper,
        bytes_written: rep.bytes_written,
        sha256_before,
        sha256_after: rep.sha256_after,
        markdown: None,
    })
}

fn read_markdown_source(md_path: Option<&Path>, md_inline: Option<&str>) -> Result<String, String> {
    match (md_inline, md_path) {
        (Some(s), None) => Ok(s.to_string()),
        (None, Some(p)) => {
            let bytes = std::fs::read(p).map_err(|e| e.to_string())?;
            decode_xml_bytes_to_string(&p.display().to_string(), bytes).map_err(|e| e.to_string())
        }
        _ => Err("specify exactly one Markdown source (from_md path or inline md)".into()),
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn apply_new_from_dotx_and_md(
    dest: &Path,
    dotx_path: &Path,
    md_path: Option<&Path>,
    md_inline: Option<&str>,
    clear_body: bool,
    title: Option<&str>,
    author: Option<&str>,
    force: bool,
) -> Result<NewCliReport, String> {
    apply_new_from_dotx_and_md_with_opts(
        dest, dotx_path, md_path, md_inline, None, clear_body, title, author, force, None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn apply_new_from_dotx_and_md_with_opts(
    dest: &Path,
    dotx_path: &Path,
    md_path: Option<&Path>,
    md_inline: Option<&str>,
    resource_dir: Option<&Path>,
    clear_body: bool,
    title: Option<&str>,
    author: Option<&str>,
    force: bool,
    sandbox: Option<&crate::mcp::McpSandbox>,
) -> Result<NewCliReport, String> {
    if dest.exists() && !force {
        return Err(format!(
            "destination '{}' already exists (pass --force to overwrite)",
            dest.display()
        ));
    }
    let md_content = read_markdown_source(md_path, md_inline)?;
    let mut prepared =
        prepare_package_from_dotx(dotx_path, clear_body).map_err(|e| e.to_string())?;

    let base_dir = crate::edit_cmds::markdown_image_base_dir(md_path, resource_dir);
    let limits = MarkdownImageLimits::default();
    let md_rep = {
        let mut store = PkgStore(&mut prepared.package);
        append_markdown_to_pkg_ext_with_image_resolver(
            &mut store,
            &md_content,
            &AppendMarkdownExtOptions {
                base: AppendMarkdownOptions {
                    after: None,
                    track_changes: false,
                    author: author.unwrap_or("wordx").to_string(),
                    date_iso: None,
                },
                no_trailing_empty_para: clear_body,
                apply_frontmatter_to_core: true,
            },
            limits,
            |url| {
                crate::edit_cmds::resolve_local_markdown_image(
                    url,
                    &base_dir,
                    limits.max_image_bytes,
                    sandbox,
                )
            },
        )
        .map_err(|e| e.to_string())?
    };

    apply_core_metadata_to_pkg(
        &mut prepared.package,
        &NewDocCoreMetadata {
            title: title.map(str::to_string),
            creator: author.map(str::to_string),
            ..Default::default()
        },
    )
    .map_err(|e| e.to_string())?;

    let save_rep = commit_package(
        &mut prepared.package,
        dest,
        dest,
        false,
        CommitOptions {
            session_backup: false,
            ..Default::default()
        },
    )?
    .ok_or_else(|| "unexpected dry-run result while writing new .docx".to_string())?;

    Ok(NewCliReport {
        path: save_rep.destination.display().to_string(),
        preset: "dotx".to_string(),
        paper: prepared.paper,
        bytes_written: save_rep.bytes_written,
        sha256_before: save_rep.sha256_before,
        sha256_after: save_rep.sha256_after,
        markdown: Some(md_rep),
    })
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn apply_new_from_md(
    dest: &Path,
    md_path: Option<&Path>,
    md_inline: Option<&str>,
    preset_raw: &str,
    paper_raw: &str,
    title: Option<&str>,
    author: Option<&str>,
    force: bool,
) -> Result<NewCliReport, String> {
    apply_new_from_md_with_opts(
        dest, md_path, md_inline, None, preset_raw, paper_raw, title, author, force, None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn apply_new_from_md_with_opts(
    dest: &Path,
    md_path: Option<&Path>,
    md_inline: Option<&str>,
    resource_dir: Option<&Path>,
    preset_raw: &str,
    paper_raw: &str,
    title: Option<&str>,
    author: Option<&str>,
    force: bool,
    sandbox: Option<&crate::mcp::McpSandbox>,
) -> Result<NewCliReport, String> {
    if dest.exists() && !force {
        return Err(format!(
            "destination '{}' already exists (pass --force to overwrite)",
            dest.display()
        ));
    }
    let md_content = read_markdown_source(md_path, md_inline)?;

    let preset = NewDocPreset::parse(preset_raw).map_err(|e| e.to_string())?;
    let paper = PaperPreset::parse(paper_raw).map_err(|e| e.to_string())?;
    let scaffold_bytes = build_scaffold_bytes_with_ext_opts(&NewDocExtOptions {
        base: NewDocOptions {
            preset,
            paper,
            title: title.map(str::to_string),
            author: author.map(str::to_string),
            force,
        },
        core: NewDocCoreMetadata {
            title: title.map(str::to_string),
            creator: author.map(str::to_string),
            ..Default::default()
        },
        no_trailing_empty_para: true,
    })
    .map_err(|e| e.to_string())?;

    let mut pkg = DocxPackage::from_bytes(scaffold_bytes).map_err(|e| e.to_string())?;
    let base_dir = crate::edit_cmds::markdown_image_base_dir(md_path, resource_dir);
    let limits = MarkdownImageLimits::default();
    let md_rep = {
        let mut store = PkgStore(&mut pkg);
        append_markdown_to_pkg_ext_with_image_resolver(
            &mut store,
            &md_content,
            &AppendMarkdownExtOptions {
                base: AppendMarkdownOptions {
                    after: None,
                    track_changes: false,
                    author: author.unwrap_or("wordx").to_string(),
                    date_iso: None,
                },
                no_trailing_empty_para: true,
                apply_frontmatter_to_core: true,
            },
            limits,
            |url| {
                crate::edit_cmds::resolve_local_markdown_image(
                    url,
                    &base_dir,
                    limits.max_image_bytes,
                    sandbox,
                )
            },
        )
        .map_err(|e| e.to_string())?
    };

    let save_rep = commit_package(
        &mut pkg,
        dest,
        dest,
        false,
        CommitOptions {
            session_backup: false,
            ..Default::default()
        },
    )?
    .ok_or_else(|| "unexpected dry-run result while writing new .docx".to_string())?;

    Ok(NewCliReport {
        path: save_rep.destination.display().to_string(),
        preset: preset.as_str().to_string(),
        paper: paper.as_str().to_string(),
        bytes_written: save_rep.bytes_written,
        sha256_before: save_rep.sha256_before,
        sha256_after: save_rep.sha256_after,
        markdown: Some(md_rep),
    })
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_new_full(
    file: &Path,
    preset_raw: &str,
    from_dotx: Option<&Path>,
    from_md: Option<&Path>,
    resource_dir: Option<&Path>,
    clear_body: bool,
    paper_raw: &str,
    title: Option<&str>,
    author: Option<&str>,
    force: bool,
    json_out: bool,
) -> Result<(), String> {
    let rep = match (from_dotx, from_md) {
        (Some(dotx_path), Some(md_path)) => apply_new_from_dotx_and_md_with_opts(
            file,
            dotx_path,
            Some(md_path),
            None,
            resource_dir,
            clear_body,
            title,
            author,
            force,
            None,
        )?,
        (Some(dotx_path), None) => {
            apply_new_from_dotx(file, dotx_path, clear_body, title, author, force)?
        }
        (None, Some(md_path)) => apply_new_from_md_with_opts(
            file,
            Some(md_path),
            None,
            resource_dir,
            preset_raw,
            paper_raw,
            title,
            author,
            force,
            None,
        )?,
        (None, None) => apply_new(file, preset_raw, paper_raw, title, author, force)?,
    };
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "[OK] Created {} (preset={}, paper={}, {} bytes)",
            crate::output::escape_terminal_text(&rep.path),
            crate::output::escape_terminal_text(&rep.preset),
            crate::output::escape_terminal_text(&rep.paper),
            rep.bytes_written
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Textboxes (<wps:txbx> / <v:textbox> / <w:txbxContent>)
// ---------------------------------------------------------------------------

pub fn cmd_textbox_list(path: &Path, part: Option<&str>, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let part_path = resolve_part_path(part);
    let doc_xml = pkg
        .read_part_string(&part_path)
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let items = list_textboxes(&idx);

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&items).map_err(|e| e.to_string())?
        );
    } else if items.is_empty() {
        println!(
            "No textboxes found in {}.",
            crate::output::escape_terminal_text(&part_path)
        );
    } else {
        for item in items {
            let mut meta = Vec::new();
            if let Some(id) = item.id.as_deref() {
                meta.push(format!("id={}", crate::output::escape_terminal_text(id)));
            }
            if let Some(name) = item.name.as_deref() {
                meta.push(format!(
                    "name={:?}",
                    crate::output::escape_terminal_text(name)
                ));
            }
            meta.push(format!("choice={}", item.has_choice));
            meta.push(format!("fallback={}", item.has_fallback));
            if !item.choice_fallback_in_sync {
                meta.push("DRIFTED".to_string());
            }
            println!(
                "#{} ({}, paras={}): {}",
                item.idx,
                meta.join(", "),
                item.para_count,
                crate::output::escape_terminal_text(&item.text_preview)
            );
        }
    }
    Ok(())
}

pub fn cmd_textbox_read(
    path: &Path,
    part: Option<&str>,
    idx: Option<usize>,
    id: Option<&str>,
    name: Option<&str>,
    anchor: Option<&str>,
    json_out: bool,
) -> Result<(), String> {
    let selector = TextboxSelector::from_args(idx, id, name, anchor).map_err(|e| e.to_string())?;
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let part_path = resolve_part_path(part);
    let doc_xml = pkg
        .read_part_string(&part_path)
        .map_err(|e| e.to_string())?;
    let doc_idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let detail = read_textbox(&doc_idx, &selector).map_err(|e| e.to_string())?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&detail).map_err(|e| e.to_string())?
        );
    } else {
        let host = detail
            .host_para_idx
            .map(|p| format!("p{p}"))
            .unwrap_or_else(|| "doc".to_string());
        println!(
            "#{} ({host}, choice={}, fallback={}, sync={}):\n{}",
            detail.idx,
            detail.has_choice,
            detail.has_fallback,
            detail.choice_fallback_in_sync,
            crate::output::escape_terminal_multiline(&detail.text)
        );
    }
    Ok(())
}

pub fn apply_textbox_replace(
    pkg: &mut DocxPackage,
    part_path: &str,
    selector: &TextboxSelector,
    old_text: Option<&str>,
    new_text: &str,
    replace_all: bool,
    opts: &EditOptions,
) -> Result<TextboxReplaceReport, String> {
    let doc_xml = pkg.read_part_string(part_path).map_err(|e| e.to_string())?;
    let doc_idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let (updated, rep) = replace_textbox_text(
        &doc_xml,
        &doc_idx,
        selector,
        old_text,
        new_text,
        replace_all,
        opts,
    )
    .map_err(|e| e.to_string())?;
    if part_path != "word/document.xml" {
        let updated_idx = DocumentIndex::parse(&updated).map_err(|e| e.to_string())?;
        if !updated_idx.ignorable_ok {
            return Err(format!(
                "{part_path} failed mc:Ignorable check after textbox edit: {:?}",
                updated_idx.missing_ignorable_prefixes
            ));
        }
    }
    pkg.set_part_string(part_path, &updated);
    Ok(rep)
}

#[derive(Debug, Serialize)]
pub struct TextboxReplaceCliReport {
    #[serde(flatten)]
    pub report: TextboxReplaceReport,
    pub part: String,
    pub dry_run: bool,
    pub destination: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_textbox_replace_text(
    input: &Path,
    output: Option<&Path>,
    part: Option<&str>,
    idx: Option<usize>,
    id: Option<&str>,
    name: Option<&str>,
    anchor: Option<&str>,
    old_text: Option<&str>,
    new_text: &str,
    all: bool,
    plain: bool,
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let selector = TextboxSelector::from_args(idx, id, name, anchor).map_err(|e| e.to_string())?;
    let part_path = resolve_part_path(part);
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: if plain {
            RichMode::Plain
        } else {
            RichMode::Markup
        },
        allow_citation_delete: false,
        word_diff: true,
        preserve_heading_props: false,
    };

    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_textbox_replace(
        &mut pkg, &part_path, &selector, old_text, new_text, all, &opts,
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;

    let out = TextboxReplaceCliReport {
        report: rep,
        part: part_path,
        dry_run,
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };

    if json_out {
        crate::output::emit_write_json(&out, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Updated textbox #{} ({} replacements, choice={}, fallback={}, track={}): {:?} -> {:?}{}",
            out.report.idx,
            out.report.replacements,
            out.report.choice_updated,
            out.report.fallback_updated,
            out.report.track_changes,
            crate::output::escape_terminal_text(&out.report.previous_text),
            crate::output::escape_terminal_text(&out.report.new_text),
            out.destination
                .as_deref()
                .map(|d| format!(" -> {}", crate::output::escape_terminal_text(d)))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub(crate) struct PkgStore<T>(pub(crate) T);

impl<T: std::borrow::Borrow<DocxPackage>> MergePackageRead for PkgStore<T> {
    fn has_part(&self, name: &str) -> bool {
        self.0.borrow().has_part(name)
    }

    fn part_names(&self) -> Vec<String> {
        self.0.borrow().part_names()
    }

    fn read_part_string(&self, name: &str) -> Result<String, ReviewError> {
        self.0
            .borrow()
            .read_part_string(name)
            .map_err(|e| ReviewError::Edit(e.to_string()))
    }

    fn read_part_bytes(&self, name: &str) -> Result<Vec<u8>, ReviewError> {
        self.0
            .borrow()
            .read_part_bytes(name)
            .map_err(|e| ReviewError::Edit(e.to_string()))
    }
}

impl<T: std::borrow::BorrowMut<DocxPackage>> MergePackageWrite for PkgStore<T> {
    fn set_part_string(&mut self, name: &str, content: &str) {
        self.0.borrow_mut().set_part_string(name, content);
    }

    fn set_part_bytes(&mut self, name: &str, data: Vec<u8>) {
        self.0.borrow_mut().set_part_bytes(name, data);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MergeCliReport {
    #[serde(flatten)]
    pub report: MergeReport,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn apply_merge(
    base_pkg: &mut DocxPackage,
    part_paths: &[PathBuf],
    break_raw: &str,
    preserve_styles: bool,
) -> Result<MergeReport, String> {
    if part_paths.is_empty() {
        return Err("at least one part .docx path is required".to_string());
    }
    let break_kind = MergeBreakKind::parse(break_raw).map_err(|e| e.to_string())?;
    let mut opened_parts = Vec::with_capacity(part_paths.len());
    for p in part_paths {
        opened_parts.push(DocxPackage::open(p).map_err(|e| e.to_string())?);
    }
    let stores: Vec<PkgStore<&DocxPackage>> = opened_parts.iter().map(PkgStore).collect();
    let refs: Vec<&PkgStore<&DocxPackage>> = stores.iter().collect();
    let mut base_store = PkgStore(base_pkg);
    merge_packages(
        &mut base_store,
        &refs,
        &MergeOptions {
            break_kind,
            preserve_styles,
        },
    )
    .map_err(|e| e.to_string())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_merge(
    base: &Path,
    parts: &[PathBuf],
    output: &Path,
    break_raw: &str,
    preserve_styles: bool,
    force: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    if !commit.dry_run && output.exists() && !force {
        return Err(format!(
            "destination '{}' already exists (pass --force to overwrite)",
            output.display()
        ));
    }
    let mut commit_for_save = commit;
    if !output.exists()
        && let Some(ref expected) = commit_for_save.expected_sha256
    {
        let expected_norm = expected.trim().to_ascii_lowercase();
        let actual = sha256_file_hex(base).map_err(|e| e.to_string())?;
        if actual != expected_norm {
            return Err(wordx_pkg::PkgError::ConcurrentModification {
                expected: expected_norm,
                actual,
            }
            .to_string());
        }
        commit_for_save.expected_sha256 = None;
    }
    let dry_run = commit_for_save.dry_run;
    let mut base_pkg = DocxPackage::open(base).map_err(|e| e.to_string())?;
    let rep = apply_merge(&mut base_pkg, parts, break_raw, preserve_styles)?;
    let save_rep = commit_package(&mut base_pkg, base, output, false, commit_for_save)?;
    let out = MergeCliReport {
        report: rep,
        dry_run,
        destination: save_rep
            .as_ref()
            .map(|r| r.destination.display().to_string()),
    };

    if json_out {
        crate::output::emit_write_json(&out, output, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let tail = out
            .destination
            .as_deref()
            .map(|d| format!(" -> {}", crate::output::escape_terminal_text(d)))
            .unwrap_or_default();
        println!(
            "{prefix} Merged {} part(s) (break={}, rels={}, media={}, num={}, bm={}, docPr={}, styles_imported={}, styles_remapped={}, notes={}){tail}",
            out.report.parts_merged,
            out.report.break_kind,
            out.report.total_rels_remapped,
            out.report.total_media_copied,
            out.report.total_numbering_remapped,
            out.report.total_bookmarks_remapped,
            out.report.total_doc_pr_remapped,
            out.report.total_styles_imported,
            out.report.total_styles_remapped,
            out.report.total_notes_remapped,
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_pass_validation_and_dirty_part_commit_parse_counts() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_parse_count_regression");
        let dir = _dir_guard.path().to_path_buf();
        let doc_path = dir.join("manuscript.docx");

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/header1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"/>
  <Override PartName="/word/footnotes.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footnotes+xml"/>
  <Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>
</Types>"#,
        );
        pkg.set_part_string(
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#,
        );
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdH1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com" TargetMode="External"/>
</Relationships>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">
  <w:body>
    <w:p w14:paraId="00000001">
      <w:bookmarkStart w:id="1" w:name="sec1"/>
      <w:hyperlink r:id="rIdH1"><w:r><w:t>Example</w:t></w:r></w:hyperlink>
      <w:bookmarkEnd w:id="1"/>
    </w:p>
    <w:sectPr/>
  </w:body>
</w:document>"#,
        );
        pkg.set_part_string(
            "word/header1.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:r><w:t>Running Header</w:t></w:r></w:p>
</w:hdr>"#,
        );
        pkg.set_part_string(
            "word/footnotes.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:id="1"><w:p><w:r><w:t>Note 1</w:t></w:r></w:p></w:footnote>
</w:footnotes>"#,
        );
        pkg.set_part_string(
            "docProps/core.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
                   xmlns:dc="http://purl.org/dc/elements/1.1/">
  <dc:title>Initial Title</dc:title>
</cp:coreProperties>"#,
        );
        pkg.save_atomic(
            &doc_path,
            SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        // 1. CLI validation via build_validate_report_from_pkg: <= 2 parses of word/document.xml
        //    and <= 2 parses per secondary story part.
        let opened = DocxPackage::open(&doc_path).unwrap();
        reset_counted_io();
        let artifacts = build_validate_report_from_pkg(&opened).unwrap();
        assert!(
            artifacts.report.ok,
            "unexpected validation errors: {:?}",
            artifacts.report.part_errors
        );
        assert_eq!(part_xml_parse_count("word/document.xml"), 2);
        assert_eq!(part_xml_parse_count("word/header1.xml"), 2);
        assert_eq!(part_xml_parse_count("word/footnotes.xml"), 2);

        // 2. MCP cached validation via build_validate_report_from_cached: 1 parse of word/document.xml.
        reset_counted_io();
        let cached_rep =
            build_validate_report_from_cached(&opened, &artifacts.doc_xml, &artifacts.idx).unwrap();
        assert!(cached_rep.ok);
        assert_eq!(part_xml_parse_count("word/document.xml"), 1);

        let commit_opts = CommitOptions {
            session_backup: false,
            dry_run: false,
            diff: false,
            word_sync: false,
            expected_sha256: None,
        };

        // 3. Metadata-only commit: 0 parses of word/document.xml.
        let mut meta_pkg = DocxPackage::open(&doc_path).unwrap();
        meta_pkg.set_part_string(
            "docProps/core.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
                   xmlns:dc="http://purl.org/dc/elements/1.1/">
  <dc:title>Updated Title</dc:title>
</cp:coreProperties>"#,
        );
        reset_counted_io();
        commit_package_with_bridge(
            &mut meta_pkg,
            &doc_path,
            &doc_path,
            false,
            commit_opts.clone(),
            None,
        )
        .unwrap();
        assert_eq!(part_xml_parse_count("word/document.xml"), 0);

        // 4. Document body edit commit: 1 single parse of word/document.xml.
        let mut doc_pkg = DocxPackage::open(&doc_path).unwrap();
        let updated_doc = doc_pkg
            .read_part_string("word/document.xml")
            .unwrap()
            .replace("Example", "Updated Example");
        doc_pkg.set_part_string("word/document.xml", &updated_doc);
        reset_counted_io();
        commit_package_with_bridge(
            &mut doc_pkg,
            &doc_path,
            &doc_path,
            false,
            commit_opts.clone(),
            None,
        )
        .unwrap();
        assert_eq!(part_xml_parse_count("word/document.xml"), 1);

        // 5. Footnotes-only edit commit: 0 parses of word/document.xml, 1 parse of word/footnotes.xml.
        let mut note_pkg = DocxPackage::open(&doc_path).unwrap();
        let updated_notes = note_pkg
            .read_part_string("word/footnotes.xml")
            .unwrap()
            .replace("Note 1", "Note 1 revised");
        note_pkg.set_part_string("word/footnotes.xml", &updated_notes);
        reset_counted_io();
        commit_package_with_bridge(
            &mut note_pkg,
            &doc_path,
            &doc_path,
            false,
            commit_opts,
            None,
        )
        .unwrap();
        assert_eq!(part_xml_parse_count("word/document.xml"), 0);
        assert_eq!(part_xml_parse_count("word/footnotes.xml"), 1);
    }

    #[test]
    fn validate_catches_bad_rels_mime_invalid_para_id_missing_rid_and_dup_rev_id() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_validate_test");
        let dir = _dir_guard.path().to_path_buf();
        let p = dir.join("bad.docx");
        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#,
        );
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body><w:p w14:paraId="A0000001"><w:ins w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>x</w:t></w:r></w:ins><w:ins w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>y</w:t></w:r></w:ins><w:r><w:drawing><a:blip xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" r:embed="rId99"/></w:drawing></w:r></w:p><w:sectPr/></w:body></w:document>"#,
        );
        pkg.save_atomic(
            &p,
            SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let rep = build_validate_report(&p).unwrap();
        assert!(!rep.ok);
        let joined = rep.part_errors.join("\n");
        assert!(joined.contains("invalid .rels ContentType"), "{joined}");
        assert!(
            joined.contains("missing <Override PartName=\"/word/document.xml\""),
            "{joined}"
        );
        assert!(joined.contains("invalid w14:paraId='A0000001'"), "{joined}");
        assert!(joined.contains("duplicate revision w:id='1'"), "{joined}");
        assert!(
            joined.contains("missing relationship Id 'rId99'"),
            "{joined}"
        );
    }

    #[test]
    fn outline_detects_en_cn_headings_styles_and_section_counts() {
        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "word/styles.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:style w:type="paragraph" w:styleId="a3"><w:name w:val="heading 2"/><w:pPr><w:outlineLvl w:val="1"/></w:pPr></w:style>"#,
                r#"</w:styles>"#,
            ),
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body>"#,
                r#"<w:p w14:paraId="11111111"><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>1. Introduction</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Body text.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p>"#,
                r#"<w:p w14:paraId="22222222"><w:pPr><w:pStyle w:val="a3"/></w:pPr><w:r><w:t>1.1 Dataset</w:t></w:r></w:p>"#,
                r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                r#"<w:p w14:paraId="33333333"><w:pPr><w:pStyle w:val="标题 1"/></w:pPr><w:r><w:t>2. 结论</w:t></w:r></w:p>"#,
                r#"<w:p w14:paraId="44444444"><w:pPr><w:outlineLvl w:val="2"/></w:pPr><w:r><w:t>2.1.1 Outlook</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );

        let rep = build_outline_report(&pkg, None).unwrap();
        assert_eq!(rep.part, "word/document.xml");
        assert_eq!(rep.section_count, 4);
        assert_eq!(rep.total_tables, 1);
        assert_eq!(rep.total_figures, 1);

        assert_eq!(rep.headings[0].level, 1);
        assert_eq!(rep.headings[0].para_id.as_deref(), Some("11111111"));
        assert_eq!(rep.headings[0].p_idx, 0);
        assert_eq!(rep.headings[0].end_p_idx, 4);
        assert_eq!(rep.headings[0].table_count, 1);
        assert_eq!(rep.headings[0].figure_count, 1);

        assert_eq!(rep.headings[1].level, 2);
        assert_eq!(rep.headings[1].text, "1.1 Dataset");
        assert_eq!(rep.headings[1].table_count, 1);
        assert_eq!(rep.headings[1].figure_count, 0);

        assert_eq!(rep.headings[2].level, 1);
        assert_eq!(rep.headings[2].text, "2. 结论");
        assert_eq!(rep.headings[3].level, 3);
        assert_eq!(rep.headings[3].text, "2.1.1 Outlook");
    }

    #[test]
    fn search_fast_path_and_render_compact_preserve_parity_and_pagination() {
        let doc_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Plain alpha </w:t></w:r><w:r><w:tab/></w:r><w:r><w:t>beta</w:t></w:r></w:p>"#,
            r#"<w:p><w:del w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:delText xml:space="preserve">old </w:delText></w:r></w:del><w:ins w:id="2" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>new</w:t></w:r></w:ins><w:r><w:t xml:space="preserve"> alpha</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Math alpha </w:t></w:r><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath><w:r><w:drawing><w:t/></w:drawing></w:r></w:p>"#,
            r#"<w:sectPr/></w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc_xml).unwrap();

        for view in [ReadView::Final, ReadView::Original, ReadView::Markup] {
            let fast_hits = search_paragraphs(doc_xml, &idx, "alpha", false, view).unwrap();
            let naive_hits: Vec<usize> = idx
                .paragraphs
                .iter()
                .filter(|p| render_paragraph_compact(p.span.slice(doc_xml), view).contains("alpha"))
                .map(|p| p.index)
                .collect();
            let fast_ids: Vec<usize> = fast_hits.iter().map(|h| h.para_idx).collect();
            assert_eq!(fast_ids, naive_hits, "parity mismatch for {view:?}");
        }

        let old_hits = search_paragraphs(doc_xml, &idx, "old", false, ReadView::Original).unwrap();
        assert_eq!(old_hits.len(), 1);
        assert_eq!(old_hits[0].text, "old  alpha");

        let markup_hits =
            search_paragraphs(doc_xml, &idx, r"\{\+new\+\}", true, ReadView::Markup).unwrap();
        assert_eq!(markup_hits.len(), 1);
        assert!(markup_hits[0].text.contains("{-old -}{+new+}"));

        // Pagination tests
        let items = vec!["alpha", "beta", "gamma", "delta"];
        let page1 = paginate_items(items.clone(), 0, 2, 1024);
        assert_eq!(page1.total, 4);
        assert_eq!(page1.returned, 2);
        assert!(page1.has_more);
        assert!(page1.truncated);
        assert_eq!(page1.next_offset, Some(2));
        assert_eq!(page1.items, vec!["alpha", "beta"]);

        // Tight max_bytes still makes forward progress (1 item) and signals has_more
        let tight = paginate_items(items, 1, 10, 1);
        assert_eq!(tight.returned, 1);
        assert_eq!(tight.items, vec!["beta"]);
        assert!(tight.has_more);
        assert_eq!(tight.next_offset, Some(2));
    }

    #[test]
    fn validate_detects_duplicate_zip_entries_duplicate_docpr_and_unused_media_warning() {
        let _dir_guard =
            crate::config::TempDirGuard::create_unique("wordx_cmd_validate_dup_zip_docpr");
        let dir = _dir_guard.path().to_path_buf();

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();

        // 1. Unused media alone stays ok=true and emits unused_media warning.
        let warn_path = dir.join("unused_media.docx");
        let mut pkg = DocxPackage::from_bytes(empty_zip.clone()).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
        );
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/live.png"/></Relationships>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Live"/><a:blip r:embed="rId1"/></wp:inline></w:drawing></w:r></w:p><w:sectPr/></w:body></w:document>"#,
        );
        pkg.set_part_bytes("word/media/live.png", {
            let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
            b.resize(50, 1);
            b
        });
        pkg.set_part_bytes("word/media/orphan.png", {
            let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
            b.resize(200, 2);
            b
        });
        pkg.save_atomic(
            &warn_path,
            SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let warn_rep = build_validate_report(&warn_path).unwrap();
        assert!(
            warn_rep.ok,
            "unused media alone should remain ok=true: {:?}",
            warn_rep.part_errors
        );
        assert_eq!(warn_rep.unused_media_count, 1);
        assert_eq!(warn_rep.unused_media_bytes, 200);
        assert_eq!(
            warn_rep.unused_media_parts,
            vec!["word/media/orphan.png".to_string()]
        );
        assert_eq!(warn_rep.warnings.len(), 1);
        assert_eq!(warn_rep.warnings[0].kind, "unused_media");

        // 2. Duplicate wp:docPr id + duplicate ZIP entry cause ok=false.
        let bad_path = dir.join("dup_docpr_and_zip.docx");
        let mut pkg2 = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg2.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/header1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"/></Types>"#,
        );
        pkg2.set_part_string(
            "word/_rels/document.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/dup.png"/></Relationships>"#,
        );
        pkg2.set_part_string(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:drawing><wp:inline><wp:docPr id="7" name="Fig 1"/><a:blip r:embed="rId1"/></wp:inline></w:drawing></w:r></w:p><w:sectPr/></w:body></w:document>"#,
        );
        pkg2.set_part_string(
            "word/header1.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"><w:p><w:r><w:drawing><wp:inline><wp:docPr id="7" name="Hdr"/></wp:inline></w:drawing></w:r></w:p></w:hdr>"#,
        );
        pkg2.set_part_bytes("word/media/dup.png", vec![1u8; 32]);
        pkg2.set_part_bytes("word/media/duq.png", vec![2u8; 32]);
        let (mut raw_bytes, _, _) = pkg2.save_to_bytes().unwrap();
        let needle = b"word/media/duq.png";
        let repl = b"word/media/dup.png";
        for i in 0..=raw_bytes.len() - needle.len() {
            if &raw_bytes[i..i + needle.len()] == needle {
                raw_bytes[i..i + needle.len()].copy_from_slice(repl);
            }
        }
        std::fs::write(&bad_path, &raw_bytes).unwrap();

        let bad_rep = build_validate_report(&bad_path).unwrap();
        assert!(!bad_rep.ok);
        assert_eq!(
            bad_rep.duplicate_zip_entries,
            vec!["word/media/dup.png".to_string()]
        );
        assert_eq!(bad_rep.duplicate_docpr_ids.len(), 1);
        assert_eq!(bad_rep.duplicate_docpr_ids[0].id, "7");
        let joined = bad_rep.part_errors.join("\n");
        assert!(
            joined.contains("duplicate ZIP entry 'word/media/dup.png'"),
            "{joined}"
        );
        assert!(joined.contains("duplicate wp:docPr id='7'"), "{joined}");
    }

    #[test]
    fn validate_report_flags_broken_and_duplicate_bookmarks() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_validate_bookmarks");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("broken_bookmarks.docx");

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
                r#"<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>"#,
                r#"<Default Extension="xml" ContentType="application/xml"/>"#,
                r#"<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>"#,
                r#"</Types>"#,
            ),
        );
        pkg.set_part_string(
            "_rels/.rels",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>"#,
                r#"</Relationships>"#,
            ),
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:bookmarkStart w:id="1" w:name="A"/><w:bookmarkStart w:id="1" w:name="B"/><w:bookmarkStart w:id="2" w:name="OrphanStart"/><w:r><w:t>Body</w:t></w:r><w:bookmarkEnd w:id="1"/><w:bookmarkEnd w:id="99"/></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &path,
            SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let out = build_validate_report(&path).unwrap();
        assert!(!out.ok);
        assert!(
            out.bookmark_errors
                .iter()
                .any(|e| e.kind == "duplicate_id" && e.id == "1")
        );
        assert!(
            out.bookmark_errors
                .iter()
                .any(|e| e.kind == "unpaired_start" && e.id == "2")
        );
        assert!(
            out.bookmark_errors
                .iter()
                .any(|e| e.kind == "unpaired_end" && e.id == "99")
        );
    }

    #[test]
    fn stats_command_counts_bilingual_and_syncs_app_xml() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_stats");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("stats.docx");

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
        );
        pkg.set_part_string(
            "docProps/app.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Words>0</Words></Properties>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:pPr><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>1. Intro</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>在ModelA模式中评估</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &path,
            SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let opened = DocxPackage::open(&path).unwrap();
        let stats = build_stats_report(
            &opened,
            &StatsOptions {
                view: StatsView::Final,
                by_section: true,
                exclude_tables: false,
                include_footnotes: false,
            },
        )
        .unwrap();
        assert_eq!(stats.en_words, 3); // "1", "Intro", "ModelA"
        assert_eq!(stats.cjk_chars, 6);
        assert_eq!(stats.total_words_equivalent, 9);
        assert_eq!(stats.sections.len(), 1);
        assert_eq!(stats.sections[0].heading, "1. Intro");

        cmd_stats(
            &path,
            None,
            StatsView::Final,
            true,
            false,
            false,
            true,
            CommitOptions {
                dry_run: false,
                word_sync: false,
                session_backup: false,
                expected_sha256: None,
                diff: false,
            },
            false,
        )
        .unwrap();

        let reloaded = DocxPackage::open(&path).unwrap();
        let app = reloaded.read_part_string("docProps/app.xml").unwrap();
        assert!(app.contains("<Words>9</Words>"));
        assert!(app.contains("<Paragraphs>2</Paragraphs>"));
    }

    #[test]
    fn validate_catches_escaping_and_unsafe_rels_targets() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_rels_escape");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("escape.docx");

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
        );
        pkg.set_part_string(
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXml" Target="../outside.xml"/></Relationships>"#,
        );
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../../../secret.txt"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org" TargetMode="External"/></Relationships>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#,
        );
        pkg.save_atomic(
            &path,
            SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let rep = build_validate_report(&path).unwrap();
        assert!(!rep.ok);
        let joined = rep.part_errors.join("\n");
        assert!(joined.contains("../../../secret.txt"), "{joined}");
        assert!(joined.contains("../outside.xml"), "{joined}");
        assert!(!joined.contains("https://example.org"), "{joined}");
    }

    #[test]
    fn new_command_scaffolds_valid_docx_passing_validate_and_academic_lint() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_new");
        let dir = _dir_guard.path().to_path_buf();

        for (preset, paper) in [
            ("blank", "a4"),
            ("academic-en", "letter"),
            ("academic-zh", "a4"),
            ("nature", "a4"),
            ("cover-letter", "letter"),
        ] {
            let path = dir.join(format!("{preset}_{paper}.docx"));
            let rep = apply_new(
                &path,
                preset,
                paper,
                Some("Sample Title"),
                Some("Author One"),
                false,
            )
            .unwrap();
            assert_eq!(rep.preset, preset);
            assert_eq!(rep.paper, paper);

            let val = build_validate_report(&path).unwrap();
            assert!(
                val.ok,
                "validate failed for {preset}: {:?}",
                val.part_errors
            );

            let pkg = DocxPackage::open(&path).unwrap();
            let issues = build_lint_issues(&pkg, LintProfile::Academic).unwrap();
            assert!(
                issues.is_empty(),
                "unexpected academic lint issues for {preset}: {issues:?}"
            );
        }
    }

    #[test]
    fn textbox_replace_syncs_choice_and_fallback_and_passes_validate() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_textbox");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("tb.docx");

        apply_new(&path, "blank", "a4", Some("TB"), Some("Tester"), false).unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        let ct = pkg.read_part_string("[Content_Types].xml").unwrap().replace(
            "</Types>",
            r#"  <Override PartName="/word/settings.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml"/>
</Types>"#,
        );
        pkg.set_part_string("[Content_Types].xml", &ct);
        let rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap()
            .replace(
                "</Relationships>",
                r#"  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>
</Relationships>"#,
            );
        pkg.set_part_string("word/_rels/document.xml.rels", &rels);
        pkg.set_part_string(
            "word/settings.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:v="urn:schemas-microsoft-com:vml">"#,
                r#"<w:body><w:p><w:r><mc:AlternateContent>"#,
                r#"<mc:Choice Requires="wps"><w:drawing><wp:anchor><wp:docPr id="1" name="Callout"/><wps:wsp><wps:txbx><w:txbxContent><w:p><w:r><w:t>Old Note</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:anchor></w:drawing></mc:Choice>"#,
                r#"<mc:Fallback><w:pict><v:shape id="_x0000_s1025" alt="Callout"><v:textbox><w:txbxContent><w:p><w:r><w:t>Old Note</w:t></w:r></w:p></w:txbxContent></v:textbox></v:shape></w:pict></mc:Fallback>"#,
                r#"</mc:AlternateContent></w:r></w:p><w:sectPr/></w:body></w:document>"#
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        cmd_textbox_replace_text(
            &path,
            None,
            None,
            Some(0),
            None,
            None,
            None,
            Some("Old"),
            "New",
            false,
            true,
            true,
            "Reviewer",
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let val = build_validate_report(&path).unwrap();
        assert!(val.ok, "validate failed: {:?}", val.part_errors);

        let pkg2 = DocxPackage::open(&path).unwrap();
        let doc2 = pkg2.read_part_string("word/document.xml").unwrap();
        let idx2 = DocumentIndex::parse(&doc2).unwrap();
        assert_eq!(idx2.textboxes.len(), 1);
        assert_eq!(idx2.textboxes[0].text, "New Note");
        assert_eq!(idx2.textboxes[0].fallback_text.as_deref(), Some("New Note"));
        let settings2 = pkg2.read_part_string("word/settings.xml").unwrap();
        assert!(settings2.contains("<w:trackRevisions"));
    }

    #[test]
    fn render_paragraph_compact_skips_mc_fallback_and_nested_txbx_content() {
        let doc = concat!(
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:v="urn:schemas-microsoft-com:vml"><w:body>"#,
            r#"<w:p><w:r><w:t>HostBefore</w:t></w:r><w:r><mc:AlternateContent>"#,
            r#"<mc:Choice Requires="wps"><w:drawing><wp:anchor><wp:docPr id="1" name="Callout"/><wps:wsp><wps:txbx><w:txbxContent><w:p><w:r><w:t>CHOICE_TOKEN callout</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:anchor></w:drawing></mc:Choice>"#,
            r#"<mc:Fallback><w:pict><v:rect><v:textbox><w:txbxContent><w:p><w:r><w:t>FALLBACK_TOKEN callout</w:t></w:r></w:p></w:txbxContent></v:textbox></v:rect></w:pict></mc:Fallback>"#,
            r#"</mc:AlternateContent></w:r></w:p>"#,
            r#"<w:p><w:r><w:pict><v:shape><v:textbox><w:txbxContent><w:p><w:r><w:t>STANDALONE_VML</w:t></w:r></w:p></w:txbxContent></v:textbox></v:shape></w:pict></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert_eq!(idx.paragraphs.len(), 4);

        let rendered: Vec<String> = idx
            .paragraphs
            .iter()
            .map(|p| render_paragraph_compact(p.span.slice(doc), ReadView::Final))
            .collect();
        assert_eq!(rendered[0], "HostBefore[Figure]");
        assert_eq!(rendered[1], "CHOICE_TOKEN callout");
        assert_eq!(rendered[2], "");
        assert_eq!(rendered[3], "STANDALONE_VML");
        let joined = rendered.join("\n");
        assert!(
            !joined.contains("FALLBACK_TOKEN"),
            "Fallback leaked: {joined}"
        );
    }

    #[test]
    fn render_paragraph_compact_decodes_sym_nobreak_hyphen_across_views_and_fields() {
        let para = concat!(
            r#"<w:p xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">"#,
            r#"<w:r><w:t>实验</w:t><w:noBreakHyphen/><w:t>样本 </w:t><w:softHyphen/><w:sym w:font="Symbol" w:char="F061"/><w:t> </w:t><w:sym w:font="Symbol" w:char="F0B1"></w:sym></w:r>"#,
            r#"<w:ins w:id="1" w:author="Ed"><w:r><w:sym w:font="Symbol" w:char="F044"/></w:r></w:ins>"#,
            r#"<w:del w:id="2" w:author="Ed"><w:r><w:sym w:font="Symbol" w:char="F062"/></w:r></w:del>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText> REF Eq1 \h </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>Eq.</w:t><w:noBreakHyphen/><w:sym w:font="Symbol" w:char="F061"/></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<m:oMath><m:r><m:t>x</m:t></m:r></m:oMath>"#,
            r#"</w:p>"#
        );
        assert_eq!(
            render_paragraph_compact(para, ReadView::Final),
            "实验\u{2011}样本 α ±ΔEq.\u{2011}α$x$"
        );
        assert_eq!(
            render_paragraph_compact(para, ReadView::Original),
            "实验\u{2011}样本 α ±βEq.\u{2011}α$x$"
        );
        assert_eq!(
            render_paragraph_compact(para, ReadView::Markup),
            "实验\u{2011}样本 α ±{+Δ+}{-β-}Eq.\u{2011}α$x$"
        );
    }

    #[test]
    fn inspect_fast_and_streaming_search_match_full_index_parity_on_large_doc() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_stream");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("large.docx");

        apply_new(&path, "blank", "a4", Some("Perf"), Some("Tester"), false).unwrap();
        let mut body = String::from(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" mc:Ignorable="w14"><w:body>"#,
        );
        for i in 0..2000 {
            if i == 3 {
                body.push_str(
                    r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t xml:space="preserve">Section needle_exact </w:t></w:r><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath><w:r><w:drawing><w:t/></w:drawing></w:r></w:p>"#,
                );
            } else if i == 777 {
                body.push_str(
                    r#"<w:tbl><w:tr><w:tc><w:p><w:del w:id="5" w:author="Bob"><w:r><w:delText>old_needle</w:delText></w:r></w:del><w:ins w:id="6" w:author="Alice"><w:r><w:t>needle_exact in table</w:t></w:r></w:ins></w:p></w:tc></w:tr></w:tbl>"#,
                );
            } else if i == 1500 {
                body.push_str(
                    r#"<w:p><mc:AlternateContent><mc:Choice Requires="wps"><w:drawing><w:txbxContent><w:p><w:r><w:t>Box needle_exact</w:t></w:r></w:p></w:txbxContent></w:drawing></mc:Choice><mc:Fallback><w:p><w:r><w:t>Fallback needle_exact</w:t></w:r></w:p></mc:Fallback></mc:AlternateContent></w:p>"#,
                );
            } else {
                body.push_str(&format!(
                    r#"<w:p><w:r><w:t>Filler paragraph {i} with baseline academic prose.</w:t></w:r></w:p>"#
                ));
            }
        }
        body.push_str("<w:sectPr/></w:body></w:document>");

        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string("word/document.xml", &body);
        pkg.set_part_string(
            "word/comments.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:comment w:id="1" w:author="Alice"><w:p><w:r><w:t>Note</w:t></w:r></w:p></w:comment></w:comments>"#,
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        let full = build_inspect_report(&path).unwrap();
        let fast = build_inspect_report_fast(&path).unwrap();
        assert!(!full.fast);
        assert!(fast.fast);
        assert_eq!(fast.sha256, full.sha256);
        assert_eq!(fast.parts_count, full.parts_count);
        assert_eq!(fast.namespaces_count, full.namespaces_count);
        assert_eq!(fast.mc_ignorable_count, full.mc_ignorable_count);
        assert_eq!(fast.ignorable_ok, full.ignorable_ok);
        assert_eq!(fast.paragraphs, full.paragraphs);
        assert_eq!(fast.tables, full.tables);
        assert_eq!(fast.drawings, full.drawings);
        assert_eq!(fast.inline_omath, full.inline_omath);
        assert_eq!(fast.display_omath_para, full.display_omath_para);
        assert_eq!(fast.revisions_ins, full.revisions_ins);
        assert_eq!(fast.revisions_del, full.revisions_del);
        assert_eq!(fast.revision_max_id, full.revision_max_id);
        assert_eq!(fast.revision_authors, full.revision_authors);
        assert_eq!(fast.comments_count, full.comments_count);
        assert_eq!(fast.fields_count, full.fields_count);

        let idx = DocumentIndex::parse(&body).unwrap();
        for (pat, is_re, view) in [
            ("needle_exact", false, ReadView::Final),
            ("old_needle", false, ReadView::Original),
            (r"\{\+needle_exact.*\+\}", true, ReadView::Markup),
            (r"\$x\$", true, ReadView::Final),
        ] {
            let expected = search_paragraphs(&body, &idx, pat, is_re, view).unwrap();
            let streamed = search_paragraphs_streaming(body.as_bytes(), pat, is_re, view).unwrap();
            assert_eq!(
                streamed.len(),
                expected.len(),
                "hit count mismatch for {pat}/{view:?}"
            );
            for (s, e) in streamed.iter().zip(expected.iter()) {
                assert_eq!(s.para_idx, e.para_idx);
                assert_eq!(s.in_table, e.in_table);
                assert_eq!(s.style, e.style);
                assert_eq!(s.text, e.text);
            }
        }
    }

    #[test]
    fn batch_validate_stats_and_lint_preserve_exact_multipart_parity() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_batch_val");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("multipart.docx");

        apply_new(&path, "blank", "a4", Some("Batch"), Some("Tester"), false).unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing">"#,
                r#"<w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>1. Intro</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Body with duplicate docPr.</w:t></w:r><w:r><w:drawing><wp:inline><wp:docPr id="7" name="Pic1"/></wp:inline></w:drawing></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
        );
        pkg.set_part_string(
            "word/header1.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing">"#,
                r#"<w:p><w:r><w:drawing><wp:inline><wp:docPr id="7" name="HdrPic"/></wp:inline></w:drawing></w:r></w:p>"#,
                r#"</w:hdr>"#,
            ),
        );
        pkg.set_part_string(
            "word/footnotes.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:id="1"><w:p><w:r><w:t>Note text.</w:t></w:r></w:p></w:footnote></w:footnotes>"#,
        );
        pkg.set_part_bytes("word/media/unused.png", vec![0x89, 0x50, 0x4E, 0x47]);
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        let val = build_validate_report(&path).unwrap();
        assert!(!val.ok);
        assert_eq!(val.duplicate_docpr_ids.len(), 1);
        assert_eq!(val.duplicate_docpr_ids[0].id, "7");
        assert_eq!(val.unused_media_count, 1);
        assert_eq!(
            val.unused_media_parts,
            vec!["word/media/unused.png".to_string()]
        );

        let reopened = DocxPackage::open(&path).unwrap();
        let stats = build_stats_report(
            &reopened,
            &StatsOptions {
                include_footnotes: true,
                ..StatsOptions::default()
            },
        )
        .unwrap();
        assert_eq!(stats.paragraphs, 2);
        assert_eq!(stats.footnotes, 1);
        assert!(stats.en_words >= 8);

        let outline = build_outline_report(&reopened, None).unwrap();
        assert_eq!(outline.headings.len(), 1);
        assert_eq!(outline.headings[0].text, "1. Intro");
    }

    #[test]
    fn submission_lint_flags_pii_and_hidden_text_and_clears_after_sanitize() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_sub_lint");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("manuscript.docx");
        apply_new(
            &path,
            "nature",
            "a4",
            Some("Clean Manuscript Title"),
            Some("Jane Author"),
            false,
        )
        .unwrap();

        let mut pkg = DocxPackage::open(&path).unwrap();
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body><w:p><w:r><w:t>Visible text. </w:t></w:r><w:r><w:rPr><w:vanish/></w:rPr><w:t>Hidden draft note</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#
        );
        pkg.set_part_string("word/document.xml", doc);
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        let opened = DocxPackage::open(&path).unwrap();
        let issues = build_lint_issues(&opened, LintProfile::from(ProfileArg::Submission)).unwrap();
        assert!(issues.iter().any(|i| i.code == "SUB001"));
        assert!(issues.iter().any(|i| i.code == "SUB004"));

        crate::doc_cmds::cmd_sanitize(
            &path,
            None,
            false,
            None,
            false,
            false,
            false,
            false,
            false,
            false,
            true,
            false,
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let reopened = DocxPackage::open(&path).unwrap();
        let after = build_lint_issues(&reopened, LintProfile::Submission).unwrap();
        assert!(
            !after.iter().any(|i| i.code.starts_with("SUB")),
            "expected no SUB* issues after sanitize, got {after:?}"
        );
    }

    #[test]
    fn presets_have_zero_naked_superscripts_and_cli_lint_audit_catch_them() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cli_naked_sup");
        let dir = _dir_guard.path().to_path_buf();

        for preset in ["nature", "academic-zh", "academic-en"] {
            let p = dir.join(format!("{preset}.docx"));
            apply_new(
                &p,
                preset,
                "a4",
                Some("Preset Title"),
                Some("Author"),
                false,
            )
            .unwrap();
            let pkg = DocxPackage::open(&p).unwrap();
            for profile in [LintProfile::Nature, LintProfile::Submission] {
                let issues = build_lint_issues(&pkg, profile).unwrap();
                assert!(
                    !issues.iter().any(|i| {
                        i.code == "CITE_NAKED_SUPERSCRIPT" || i.code == "FMT_SUPERSCRIPT_LEAK"
                    }),
                    "unexpected superscript false positive on preset {preset} ({profile:?}): {issues:?}"
                );
            }
            let audit = crate::cite_cmds::apply_cite_audit(&pkg, None, None, None, None).unwrap();
            assert!(
                audit.naked_superscripts.is_empty(),
                "unexpected naked superscript on preset {preset}: {:?}",
                audit.naked_superscripts
            );
        }

        let target = dir.join("nature.docx");
        let mut pkg = DocxPackage::open(&target).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>Observed weakening</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>12</w:t></w:r><w:r><w:t xml:space="preserve"> with</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t xml:space="preserve"> this phrase leaked </w:t></w:r><w:r><w:t>text.</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(&mut pkg, &target, &target, false, CommitOptions::default()).unwrap();

        let reopened = DocxPackage::open(&target).unwrap();
        let issues = build_lint_issues(&reopened, LintProfile::Nature).unwrap();
        assert!(issues.iter().any(|i| i.code == "CITE_NAKED_SUPERSCRIPT"));
        assert!(issues.iter().any(|i| i.code == "FMT_SUPERSCRIPT_LEAK"));
        let audit = crate::cite_cmds::apply_cite_audit(&reopened, None, None, None, None).unwrap();
        assert_eq!(audit.naked_superscripts.len(), 1);
        assert_eq!(audit.naked_superscripts[0].text, "12");
        assert!(!audit.is_clean);
    }

    #[test]
    fn presets_have_zero_acronym_or_symbol_lint_and_cli_catches_acr_sym() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cli_acr_sym");
        let dir = _dir_guard.path().to_path_buf();

        for preset in ["nature", "academic-en", "academic-zh"] {
            let p = dir.join(format!("{preset}.docx"));
            apply_new(
                &p,
                preset,
                "a4",
                Some("Preset Title"),
                Some("Author"),
                false,
            )
            .unwrap();
            let pkg = DocxPackage::open(&p).unwrap();
            for profile in [
                LintProfile::Academic,
                LintProfile::Nature,
                LintProfile::Submission,
            ] {
                let issues = build_lint_issues(&pkg, profile).unwrap();
                assert!(
                    issues
                        .iter()
                        .all(|i| !matches!(i.code.as_str(), "ACR001" | "ACR002" | "SYM001")),
                    "unexpected ACR/SYM false positive on preset {preset} ({profile:?}): {issues:?}"
                );
            }
        }

        let target = dir.join("nature.docx");
        let mut pkg = DocxPackage::open(&target).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><w:r><w:t>Greenhouse gas (GHG) forcing drives changes in damping ratio (</w:t></w:r><m:oMath><m:r><m:t>ψ</m:t></m:r></m:oMath><w:r><w:t>) across model(s).</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>These greenhouse gases also alter damping ratio (</w:t></w:r><m:oMath><m:r><m:t>ψ</m:t></m:r></m:oMath><w:r><w:t>).</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(&mut pkg, &target, &target, false, CommitOptions::default()).unwrap();

        let reopened = DocxPackage::open(&target).unwrap();
        for profile in [
            LintProfile::Academic,
            LintProfile::Nature,
            LintProfile::Submission,
        ] {
            let issues = build_lint_issues(&reopened, profile).unwrap();
            assert!(
                issues.iter().any(|i| i.code == "ACR001"),
                "{profile:?}: {issues:?}"
            );
            assert!(
                issues.iter().any(|i| i.code == "ACR002"),
                "{profile:?}: {issues:?}"
            );
            assert!(
                issues.iter().any(|i| i.code == "SYM001"),
                "{profile:?}: {issues:?}"
            );
        }
    }

    #[test]
    fn semantic_exit_code_classification_and_check_dir_work() {
        assert_eq!(
            classify_error_exit_code("I/O error: not found"),
            EXIT_RUNTIME_ERROR
        );
        assert_eq!(
            classify_error_exit_code("document validation failed"),
            EXIT_VALIDATION_OR_LINT_FAIL
        );
        assert_eq!(
            classify_error_exit_code("lint threshold exceeded (Warning): 0 error(s), 1 warning(s)"),
            EXIT_VALIDATION_OR_LINT_FAIL
        );
        assert_eq!(
            classify_error_exit_code("check-dir validation/lint failed: 2 file(s) failed"),
            EXIT_VALIDATION_OR_LINT_FAIL
        );
        assert_eq!(
            crate::doc_cmds::SyncFrontmatterError::ParityCheckFailed {
                diverged: 1,
                total: 2,
            }
            .exit_code(),
            EXIT_VALIDATION_OR_LINT_FAIL
        );
        assert_eq!(
            crate::doc_cmds::SyncFrontmatterError::Runtime(
                "concurrent modification detected (expected sha256 'a', actual 'b')".to_string()
            )
            .exit_code(),
            EXIT_SHA256_CONFLICT
        );
        assert_eq!(EXIT_USAGE_ERROR, 4);
        assert_eq!(
            classify_error_exit_code(
                "concurrent modification detected (expected sha256 'a', actual 'b')"
            ),
            EXIT_SHA256_CONFLICT
        );

        let warn_only = vec![LintIssue {
            code: "W005".to_string(),
            severity: LintSeverity::Warning,
            para_idx: Some(0),
            message: "hyphen".to_string(),
            snippet: "1990-2020".to_string(),
        }];
        assert!(!lint_exceeds_threshold(&warn_only, FailOn::None));
        assert!(!lint_exceeds_threshold(&warn_only, FailOn::Error));
        assert!(lint_exceeds_threshold(&warn_only, FailOn::Warning));

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_checkdir");
        let dir = _dir_guard.path().to_path_buf();
        let sub = dir.join("nested");
        std::fs::create_dir_all(&sub).unwrap();

        let clean_doc = dir.join("clean.docx");
        let lock_doc = dir.join("~$clean.docx");
        let warn_doc = sub.join("warn.docx");
        apply_new(
            &clean_doc,
            "blank",
            "a4",
            Some("Clean"),
            Some("Author"),
            false,
        )
        .unwrap();
        apply_new(
            &warn_doc,
            "blank",
            "a4",
            Some("Warn"),
            Some("Author"),
            false,
        )
        .unwrap();
        std::fs::write(&lock_doc, "not-a-valid-zip-lock-file").unwrap();

        let mut pkg = DocxPackage::open(&warn_doc).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>Span 2020-2025 here.</w:t></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
        );
        commit_package(
            &mut pkg,
            &warn_doc,
            &warn_doc,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        // Non-recursive skips lock file & nested dir
        let shallow = run_check_dir_report(
            &dir.display().to_string(),
            LintProfile::Academic,
            FailOn::Warning,
            false,
            false,
        )
        .unwrap();
        assert_eq!(shallow.total_files, 1);
        assert_eq!(shallow.passed_files, 1);
        assert_eq!(shallow.failed_files, 0);

        // Recursive glob finds both clean & warn (still skipping ~$clean.docx)
        let glob_pat = format!("{}/**/*.docx", dir.display());
        let deep_warn = run_check_dir_report(
            &glob_pat,
            LintProfile::Academic,
            FailOn::Warning,
            false,
            false,
        )
        .unwrap();
        assert_eq!(deep_warn.total_files, 2);
        assert_eq!(deep_warn.passed_files, 1);
        assert_eq!(deep_warn.failed_files, 1);
        assert_eq!(deep_warn.runtime_error_files, 0);

        // Under FailOn::Error, warning-only file passes
        let deep_err = run_check_dir_report(
            &dir.display().to_string(),
            LintProfile::Academic,
            FailOn::Error,
            true,
            false,
        )
        .unwrap();
        assert_eq!(deep_err.total_files, 2);
        assert_eq!(deep_err.passed_files, 2);
        assert_eq!(deep_err.failed_files, 0);
    }

    #[test]
    fn template_inspect_and_fill_across_body_header_and_table_rows() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_tpl");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("tpl.docx");
        let data_path = dir.join("vars.json");

        apply_new(
            &path,
            "blank",
            "a4",
            Some("Template"),
            Some("Tester"),
            false,
        )
        .unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Hello {{</w:t></w:r><w:proofErr w:type="spellStart"/><w:r><w:rPr><w:b/></w:rPr><w:t>recipient</w:t></w:r><w:r><w:t>}}</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Item</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Val</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>{{#rows}}{{k}}</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>{{v}}{{/rows}}</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:sectPr/></w:body></w:document>"#
        );
        pkg.set_part_string("word/document.xml", doc);
        pkg.set_part_string(
            "word/header1.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Ref: {{doc_code}}</w:t></w:r></w:p></w:hdr>"#,
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        let opened = DocxPackage::open(&path).unwrap();
        let insp = apply_template_inspect(&opened, false).unwrap();
        assert!(insp.variables.iter().any(|v| v.name == "recipient"));
        assert!(insp.variables.iter().any(|v| v.name == "doc_code"));
        assert!(insp.variables.iter().any(|v| v.name == "rows"));

        std::fs::write(
            &data_path,
            r#"{"recipient":"Dr. Chen","doc_code":"WX-72","rows":[{"k":"A","v":"1"},{"k":"B","v":"2"}]}"#,
        )
        .unwrap();
        cmd_template_fill(
            &path,
            None,
            &data_path,
            true,
            false,
            false,
            "Tester",
            false,
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let filled_pkg = DocxPackage::open(&path).unwrap();
        let val = build_validate_report(&path).unwrap();
        assert!(val.ok, "validate failed: {:?}", val.part_errors);
        let filled_doc = filled_pkg.read_part_string("word/document.xml").unwrap();
        let filled_hdr = filled_pkg.read_part_string("word/header1.xml").unwrap();
        assert!(filled_doc.contains("Dr. Chen"));
        assert!(filled_doc.contains("<w:b/>"));
        assert_eq!(
            DocumentIndex::parse(&filled_hdr).unwrap().paragraphs[0].final_text,
            "Ref: WX-72"
        );
        let idx = DocumentIndex::parse(&filled_doc).unwrap();
        assert_eq!(idx.paragraphs[0].final_text, "Hello Dr. Chen");
        let rows = wordx_span::parse_table_structure(&filled_doc, idx.tables[0].span).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1].cells[0].text, "A");
        assert_eq!(rows[2].cells[1].text, "2");
    }

    #[test]
    fn xref_sync_pageref_and_lint_xref_diagnostics_work() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_xref");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("xref_lint.docx");

        apply_new(&path, "blank", "a4", Some("Xref"), Some("Tester"), false).unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t xml:space="preserve">See page </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF _BmFig1 \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>9</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t xml:space="preserve"> and </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF _DeadBm \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>5</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#,
                r#"<w:p><w:bookmarkStart w:id="1" w:name="_BmFig1"/><w:r><w:t>Figure 1. Linked by page.</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
                r#"<w:p><w:r><w:t>Table 1. Unreferenced orphan.</w:t></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        let mut pkg2 = DocxPackage::open(&path).unwrap();
        let rep = crate::figure_cmds::apply_xref_sync(&mut pkg2).unwrap();
        assert_eq!(rep.pageref_updated, 1);
        assert_eq!(rep.broken_refs.len(), 1);
        commit_package(&mut pkg2, &path, &path, false, CommitOptions::default()).unwrap();

        let opened = DocxPackage::open(&path).unwrap();
        let synced_doc = opened.read_part_string("word/document.xml").unwrap();
        assert!(
            DocumentIndex::parse(&synced_doc).unwrap().paragraphs[0]
                .final_text
                .contains("See page 2")
        );
        let issues = build_lint_issues(&opened, LintProfile::Academic).unwrap();
        assert!(
            issues
                .iter()
                .any(|i| i.code == "XREF001" && i.message.contains("_DeadBm"))
        );
        assert!(
            issues
                .iter()
                .any(|i| i.code == "XREF002" && i.message.contains("Table 1"))
        );
        assert!(
            !issues
                .iter()
                .any(|i| i.code == "XREF002" && i.message.contains("Figure 1"))
        );
    }

    #[test]
    fn dry_run_diff_preview_and_doctor_diagnostics_work() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_doctor_diff");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("sample.docx");

        apply_new(
            &path,
            "blank",
            "a4",
            Some("Title One"),
            Some("Author"),
            false,
        )
        .unwrap();
        let mut modified = DocxPackage::open(&path).unwrap();
        let old_doc = modified.read_part_string("word/document.xml").unwrap();
        let new_doc = old_doc.replace("Title One", "Title Updated");
        modified.set_part_string("word/document.xml", &new_doc);

        let diff = build_package_diff_preview(&path, &modified).unwrap();
        assert!(
            diff.contains("--- a/sample.docx (word/document.xml paragraphs)"),
            "diff: {diff}"
        );
        assert!(diff.contains("-[p0] Title One"), "diff: {diff}");
        assert!(diff.contains("+[p0] Title Updated"), "diff: {diff}");

        let doc_rep = run_doctor_report();
        assert!(!doc_rep.version.is_empty());
        assert_eq!(
            doc_rep.mcp_tools_count,
            crate::mcp::tool_definitions().len()
        );
        assert!(doc_rep.checks.iter().any(|c| c.name == "better_bibtex_rpc"));
        assert!(doc_rep.checks.iter().any(|c| c.name == "temp_dir" && c.ok));
        if let Ok(home) = std::env::var("HOME") {
            let trimmed_home = home.trim_end_matches(['/', '\\']);
            if !trimmed_home.is_empty() {
                let sample = format!(
                    "prefs.js ({trimmed_home}/Library/Application Support/Zotero/prefs.js)"
                );
                let redacted = redact_home_path(&sample);
                assert!(!redacted.contains(trimmed_home), "redacted: {redacted}");
                assert!(redacted.contains("~/Library/Application Support/Zotero/prefs.js"));
                for c in &doc_rep.checks {
                    assert!(
                        !c.detail.contains(trimmed_home),
                        "doctor check '{}' leaked HOME: {}",
                        c.name,
                        c.detail
                    );
                }
            }
        }
    }

    #[test]
    fn diff_preview_preserves_equations_and_figure_placeholders() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_diff_preview");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("math_fig.docx");

        apply_new(&path, "blank", "a4", Some("Intro"), None, false).unwrap();
        {
            let mut pkg = DocxPackage::open(&path).unwrap();
            pkg.set_part_string(
                "word/document.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">"#,
                    r#"<w:body>"#,
                    r#"<w:p><w:r><w:t xml:space="preserve">We compute </w:t></w:r><m:oMath><m:r><m:t>E=mc^2</m:t></m:r></m:oMath><w:r><w:t xml:space="preserve"> and </w:t></w:r><m:oMathPara><m:oMath><m:r><m:t>a+b</m:t></m:r></m:oMath></m:oMathPara><w:r><w:t>.</w:t></w:r></w:p>"#,
                    r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1304" w:bottom="1440" w:left="1304" w:gutter="284"/></w:sectPr>"#,
                    r#"</w:body></w:document>"#,
                ),
            );
            pkg.save_atomic(
                &path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }

        // 1. Math-heavy text edit preserves $...$ and $$...$$ in --diff preview
        let mut math_mod = DocxPackage::open(&path).unwrap();
        let old_doc = math_mod.read_part_string("word/document.xml").unwrap();
        math_mod.set_part_string(
            "word/document.xml",
            &old_doc.replace("We compute ", "We derive "),
        );
        let math_diff = build_package_diff_preview(&path, &math_mod).unwrap();
        assert!(
            math_diff.contains("-[p0] We compute $E=mc^2$ and $$a+b$$."),
            "math_diff: {math_diff}"
        );
        assert!(
            math_diff.contains("+[p0] We derive $E=mc^2$ and $$a+b$$."),
            "math_diff: {math_diff}"
        );

        // 2. figure insert --diff shows +[p1] [Figure] instead of blank line
        let png_path = dir.join("tiny.png");
        let mut png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png_bytes.extend_from_slice(&400u32.to_be_bytes());
        png_bytes.extend_from_slice(&200u32.to_be_bytes());
        png_bytes.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
        std::fs::write(&png_path, png_bytes).unwrap();

        let mut fig_mod = DocxPackage::open(&path).unwrap();
        crate::figure_cmds::apply_figure_insert(
            &mut fig_mod,
            &png_path,
            Some("p0"),
            None,
            Some(8.0),
            None,
            Some("Figure 1"),
            Some("Plot"),
        )
        .unwrap();
        let fig_diff = build_package_diff_preview(&path, &fig_mod).unwrap();
        assert!(fig_diff.contains("+[p1] [Figure]"), "fig_diff: {fig_diff}");
        assert!(fig_diff.contains("+[p2] Figure 1"), "fig_diff: {fig_diff}");
    }

    #[test]
    fn doctor_windows_word_com_status_formatting_and_bounded_probe_work() {
        let ok_check = build_windows_word_doctor_check(true);
        assert_eq!(ok_check.name, "microsoft_word");
        assert!(ok_check.ok);
        assert_eq!(ok_check.status, "ok");
        assert_eq!(
            ok_check.detail,
            "Word.Application COM registered (Windows COM bridge available)"
        );
        assert!(!ok_check.detail.contains("macOS"));

        let missing_check = build_windows_word_doctor_check(false);
        assert_eq!(missing_check.name, "microsoft_word");
        assert!(!missing_check.ok);
        assert_eq!(missing_check.status, "unavailable");
        assert_eq!(missing_check.detail, "Word.Application COM not registered");
        assert!(!missing_check.detail.contains("macOS"));

        assert!(!run_bounded_status_check(
            std::process::Command::new("wordx_nonexistent_probe_bin_xyz"),
            std::time::Duration::from_millis(200),
        ));

        #[cfg(target_os = "windows")]
        {
            let mut ok_cmd = std::process::Command::new("cmd.exe");
            ok_cmd.args(["/C", "exit", "0"]);
            assert!(run_bounded_status_check(
                ok_cmd,
                std::time::Duration::from_secs(2)
            ));

            let mut fail_cmd = std::process::Command::new("cmd.exe");
            fail_cmd.args(["/C", "exit", "1"]);
            assert!(!run_bounded_status_check(
                fail_cmd,
                std::time::Duration::from_secs(2)
            ));

            assert!(probe_windows_registry_key(r"HKLM\SOFTWARE\Classes"));
            assert!(!probe_windows_registry_key(
                r"HKLM\SOFTWARE\Classes\Wordx.Nonexistent.ProbeKey.99999"
            ));

            let rep = run_doctor_report();
            let word_check = rep
                .checks
                .iter()
                .find(|c| c.name == "microsoft_word")
                .expect("microsoft_word check missing");
            assert!(
                !word_check.detail.contains("macOS"),
                "Windows doctor check must not report macOS message: {}",
                word_check.detail
            );
            assert!(
                word_check.detail.contains("Word.Application COM"),
                "unexpected Windows microsoft_word detail: {}",
                word_check.detail
            );
        }

        #[cfg(unix)]
        {
            assert!(run_bounded_status_check(
                std::process::Command::new("true"),
                std::time::Duration::from_secs(2),
            ));
            assert!(!run_bounded_status_check(
                std::process::Command::new("false"),
                std::time::Duration::from_secs(2),
            ));
        }
    }

    #[test]
    fn doctor_windows_libreoffice_fallback_paths_resolve_and_dedup() {
        let default_candidates = windows_libreoffice_candidate_paths_from(None, None);
        assert_eq!(default_candidates.len(), 2);
        assert_eq!(
            default_candidates[0],
            PathBuf::from(r"C:\Program Files")
                .join("LibreOffice")
                .join("program")
                .join("soffice.exe")
        );
        assert_eq!(
            default_candidates[1],
            PathBuf::from(r"C:\Program Files (x86)")
                .join("LibreOffice")
                .join("program")
                .join("soffice.exe")
        );

        let same_as_default = windows_libreoffice_candidate_paths_from(
            Some(r"C:\Program Files"),
            Some(r"C:\Program Files (x86)"),
        );
        assert_eq!(same_as_default, default_candidates);

        let _root_guard = crate::config::TempDirGuard::create_unique("wordx_doctor_lo_test");
        let root = _root_guard.path().to_path_buf();
        let pf_dir = root.join("ProgramFiles");
        let pf86_dir = root.join("ProgramFilesX86");
        let pf_str = pf_dir.to_string_lossy().to_string();
        let pf86_str = pf86_dir.to_string_lossy().to_string();

        let custom_candidates =
            windows_libreoffice_candidate_paths_from(Some(&pf_str), Some(&pf86_str));
        assert_eq!(custom_candidates.len(), 4);
        assert_eq!(
            custom_candidates[0],
            pf_dir
                .join("LibreOffice")
                .join("program")
                .join("soffice.exe")
        );
        assert_eq!(
            custom_candidates[1],
            pf86_dir
                .join("LibreOffice")
                .join("program")
                .join("soffice.exe")
        );

        // Only inspect the temp-dir candidates here so host C:\Program Files does not interfere.
        let temp_only = &custom_candidates[..2];
        assert_eq!(find_first_existing_binary(temp_only), None);

        let x86_soffice = pf86_dir
            .join("LibreOffice")
            .join("program")
            .join("soffice.exe");
        std::fs::create_dir_all(x86_soffice.parent().unwrap()).unwrap();
        std::fs::write(&x86_soffice, b"").unwrap();
        assert_eq!(
            find_first_existing_binary(temp_only),
            Some(redact_home_path(&x86_soffice.display().to_string()))
        );

        let pf_soffice = pf_dir
            .join("LibreOffice")
            .join("program")
            .join("soffice.exe");
        std::fs::create_dir_all(pf_soffice.parent().unwrap()).unwrap();
        std::fs::write(&pf_soffice, b"").unwrap();
        assert_eq!(
            find_first_existing_binary(temp_only),
            Some(redact_home_path(&pf_soffice.display().to_string()))
        );
    }

    #[test]
    fn validate_decodes_utf8_bom_and_utf16_le_be_parts_and_flags_truncated_utf16() {
        fn encode_utf8_bom(s: &str) -> Vec<u8> {
            let mut out = vec![0xEF, 0xBB, 0xBF];
            out.extend_from_slice(s.as_bytes());
            out
        }
        fn encode_utf16_le(s: &str) -> Vec<u8> {
            let mut out = vec![0xFF, 0xFE];
            for u in s.encode_utf16() {
                out.extend_from_slice(&u.to_le_bytes());
            }
            out
        }
        fn encode_utf16_be(s: &str) -> Vec<u8> {
            let mut out = vec![0xFE, 0xFF];
            for u in s.encode_utf16() {
                out.extend_from_slice(&u.to_be_bytes());
            }
            out
        }

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_validate_bom");
        let dir = _dir_guard.path().to_path_buf();

        let valid_path = dir.join("bom_valid.docx");
        apply_new(
            &valid_path,
            "blank",
            "a4",
            Some("Sample Document"),
            Some("Author One"),
            false,
        )
        .unwrap();
        {
            let mut pkg = DocxPackage::open(&valid_path).unwrap();
            let ct = pkg.read_part_string("[Content_Types].xml").unwrap();
            let rels = pkg
                .read_part_string("word/_rels/document.xml.rels")
                .unwrap();
            let doc = pkg.read_part_string("word/document.xml").unwrap();
            let styles = pkg.read_part_string("word/styles.xml").unwrap();
            pkg.try_set_part_bytes("[Content_Types].xml", encode_utf8_bom(&ct))
                .unwrap();
            pkg.try_set_part_bytes("word/_rels/document.xml.rels", encode_utf16_le(&rels))
                .unwrap();
            pkg.try_set_part_bytes("word/document.xml", encode_utf16_le(&doc))
                .unwrap();
            pkg.try_set_part_bytes("word/styles.xml", encode_utf16_be(&styles))
                .unwrap();
            pkg.try_set_part_bytes(
                "word/settings.xml",
                encode_utf8_bom(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#,
                ),
            )
            .unwrap();
            pkg.save_atomic(
                &valid_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }
        let valid_rep = build_validate_report(&valid_path).unwrap();
        assert!(
            valid_rep.ok,
            "expected valid BOM/UTF-16 docx to pass validate: {:?}",
            valid_rep.part_errors
        );

        let bad_styles_path = dir.join("bad_styles_utf16.docx");
        std::fs::copy(&valid_path, &bad_styles_path).unwrap();
        {
            let mut pkg = DocxPackage::open(&bad_styles_path).unwrap();
            pkg.try_set_part_bytes("word/styles.xml", vec![0xFF, 0xFE, b'<', 0x00, b'w'])
                .unwrap();
            pkg.save_atomic(
                &bad_styles_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }
        let bad_styles_rep = build_validate_report(&bad_styles_path).unwrap();
        assert!(!bad_styles_rep.ok);
        let joined_styles = bad_styles_rep.part_errors.join("\n");
        assert!(
            joined_styles.contains("word/styles.xml") && joined_styles.contains("truncated UTF-16"),
            "unexpected part_errors: {joined_styles}"
        );

        let bad_num_path = dir.join("bad_numbering_utf16.docx");
        std::fs::copy(&valid_path, &bad_num_path).unwrap();
        {
            let mut pkg = DocxPackage::open(&bad_num_path).unwrap();
            pkg.try_set_part_bytes("word/numbering.xml", vec![0xFE, 0xFF, 0x00, b'<', 0x00])
                .unwrap();
            pkg.save_atomic(
                &bad_num_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }
        let bad_num_rep = build_validate_report(&bad_num_path).unwrap();
        assert!(!bad_num_rep.ok);
        let joined_num = bad_num_rep.part_errors.join("\n");
        assert!(
            joined_num.contains("word/numbering.xml") && joined_num.contains("truncated UTF-16"),
            "unexpected part_errors: {joined_num}"
        );

        let bad_doc_path = dir.join("bad_doc_utf16.docx");
        std::fs::copy(&valid_path, &bad_doc_path).unwrap();
        {
            let mut pkg = DocxPackage::open(&bad_doc_path).unwrap();
            pkg.try_set_part_bytes("word/document.xml", vec![0xFF, 0xFE, b'<', 0x00, b'w'])
                .unwrap();
            pkg.save_atomic(
                &bad_doc_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }
        let bad_doc_err = build_validate_report(&bad_doc_path).unwrap_err();
        assert!(
            bad_doc_err.contains("truncated UTF-16"),
            "unexpected doc error: {bad_doc_err}"
        );
    }

    #[test]
    fn commit_package_canonical_in_place_reopen_on_error_and_post_close_sha256_guard() {
        use std::cell::RefCell;
        use wordx_bridge::{BridgeError, FieldSyncBridgeReport, PageLine, WordBridge};

        struct MockCommitBridge {
            was_open: bool,
            flush_edit_on_close: Option<String>,
            fail_reopen: bool,
            events: RefCell<Vec<String>>,
        }

        impl WordBridge for MockCommitBridge {
            fn is_live(&self) -> bool {
                true
            }

            fn save_and_close(&self, doc_path: &Path) -> Result<bool, BridgeError> {
                self.events.borrow_mut().push("save_and_close".to_string());
                if let Some(ref flushed_text) = self.flush_edit_on_close {
                    let mut disk_pkg = DocxPackage::open(doc_path)
                        .map_err(|e| BridgeError::Automation(e.to_string()))?;
                    let xml = disk_pkg
                        .read_part_string("word/document.xml")
                        .map_err(|e| BridgeError::Automation(e.to_string()))?;
                    let updated = xml.replace("Initial Body", flushed_text);
                    disk_pkg.set_part_string("word/document.xml", &updated);
                    disk_pkg
                        .save_atomic(
                            doc_path,
                            SaveOptions {
                                session_backup: false,
                                strip_quarantine: false,
                                expected_sha256: None,
                            },
                        )
                        .map_err(|e| BridgeError::Automation(e.to_string()))?;
                }
                Ok(self.was_open)
            }

            fn reopen(&self, _doc_path: &Path) -> Result<(), BridgeError> {
                self.events.borrow_mut().push("reopen".to_string());
                if self.fail_reopen {
                    Err(BridgeError::Automation("mock reopen failure".to_string()))
                } else {
                    Ok(())
                }
            }

            fn locate_phrase(
                &self,
                _doc_path: &Path,
                _phrase: &str,
            ) -> Result<Option<PageLine>, BridgeError> {
                Err(BridgeError::UnsupportedPlatform)
            }

            fn export_pdf(&self, _doc_path: &Path, _out_pdf: &Path) -> Result<(), BridgeError> {
                Err(BridgeError::UnsupportedPlatform)
            }

            fn sync_fields(&self, _doc_path: &Path) -> Result<FieldSyncBridgeReport, BridgeError> {
                Err(BridgeError::UnsupportedPlatform)
            }
        }

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_commit_bridge");
        let dir = _dir_guard.path().to_path_buf();
        let sub_dir = dir.join("sub");
        std::fs::create_dir_all(&sub_dir).unwrap();

        let doc_path = dir.join("paper.docx");
        apply_new(
            &doc_path,
            "blank",
            "a4",
            Some("Initial Body"),
            Some("Tester"),
            false,
        )
        .unwrap();

        // 1. Relative/non-canonical/case-variant path equivalence checks (no CWD mutation).
        let dot_traversal = dir.join("sub").join("..").join(".").join("paper.docx");
        assert!(is_same_target_path(&doc_path, &dot_traversal));
        assert!(!is_same_target_path(&doc_path, &dir.join("other.docx")));
        if let Ok(cwd) = std::env::current_dir() {
            let rel_probe = Path::new("wordx_nonexistent_probe_210.docx");
            let abs_probe = cwd.join(".").join("wordx_nonexistent_probe_210.docx");
            assert!(is_same_target_path(rel_probe, &abs_probe));
            #[cfg(windows)]
            {
                let upper_probe = cwd.join(".").join("WORDX_NONEXISTENT_PROBE_210.DOCX");
                assert!(is_same_target_path(rel_probe, &upper_probe));
            }
        }
        #[cfg(windows)]
        {
            let case_variant = dir.join("PAPER.DOCX");
            assert!(is_same_target_path(&doc_path, &case_variant));
            let verbatim = PathBuf::from(format!(r"\\?\{}", doc_path.display()));
            assert!(is_same_target_path(&doc_path, &verbatim));
        }

        // 2. Non-raw-equal in-place path with an actual edit triggers word_sync + session_backup.
        let mut pkg_inplace = DocxPackage::open(&doc_path).unwrap();
        let doc_xml = pkg_inplace.read_part_string("word/document.xml").unwrap();
        pkg_inplace.set_part_string(
            "word/document.xml",
            &doc_xml.replace(
                "</w:body>",
                "<w:p><w:r><w:t>edited</w:t></w:r></w:p></w:body>",
            ),
        );
        let sync_bridge = MockCommitBridge {
            was_open: true,
            flush_edit_on_close: None,
            fail_reopen: false,
            events: RefCell::new(Vec::new()),
        };
        #[cfg(windows)]
        let target_equiv = dir.join("sub").join("..").join(".").join("PAPER.DOCX");
        #[cfg(not(windows))]
        let target_equiv = dot_traversal.clone();

        let rep = commit_package_with_bridge(
            &mut pkg_inplace,
            &doc_path,
            &target_equiv,
            false,
            CommitOptions {
                word_sync: true,
                session_backup: true,
                ..Default::default()
            },
            Some(&sync_bridge),
        )
        .unwrap()
        .expect("non-dry-run save report");
        assert!(rep.backup_path.is_some());
        assert_eq!(
            *sync_bridge.events.borrow(),
            vec!["save_and_close", "reopen"]
        );

        // Distinct output path does not trigger word_sync or session_backup.
        let other_out = dir.join("copy_out.docx");
        let skipped_bridge = MockCommitBridge {
            was_open: true,
            flush_edit_on_close: None,
            fail_reopen: false,
            events: RefCell::new(Vec::new()),
        };
        let mut pkg_copy = DocxPackage::open(&doc_path).unwrap();
        let copy_rep = commit_package_with_bridge(
            &mut pkg_copy,
            &doc_path,
            &other_out,
            false,
            CommitOptions {
                word_sync: true,
                session_backup: true,
                ..Default::default()
            },
            Some(&skipped_bridge),
        )
        .unwrap()
        .unwrap();
        assert!(copy_rep.backup_path.is_none());
        assert!(skipped_bridge.events.borrow().is_empty());

        // 3. Reopen is always attempted on save_atomic error without masking the primary error.
        let mut pkg_err = DocxPackage::open(&doc_path).unwrap();
        let reopen_err_bridge = MockCommitBridge {
            was_open: true,
            flush_edit_on_close: None,
            fail_reopen: true,
            events: RefCell::new(Vec::new()),
        };
        let err = commit_package_with_bridge(
            &mut pkg_err,
            &doc_path,
            &doc_path,
            false,
            CommitOptions {
                word_sync: true,
                expected_sha256: Some("0".repeat(64)),
                ..Default::default()
            },
            Some(&reopen_err_bridge),
        )
        .unwrap_err();
        assert_eq!(classify_error_exit_code(&err), EXIT_SHA256_CONFLICT);
        assert!(
            err.contains("concurrent modification detected"),
            "unexpected primary error: {err}"
        );
        assert_eq!(
            *reopen_err_bridge.events.borrow(),
            vec!["save_and_close", "reopen"]
        );

        // 4. Post-close SHA-256 guard detects edits flushed by save_and_close, reopens, and preserves disk.
        let pre_sha = sha256_file_hex(&doc_path).unwrap();
        let mut pkg_stale = DocxPackage::open(&doc_path).unwrap();
        let orig_xml = pkg_stale.read_part_string("word/document.xml").unwrap();
        pkg_stale.set_part_string(
            "word/document.xml",
            &orig_xml.replace("Initial Body", "CLI Stale Overwrite"),
        );
        let flush_bridge = MockCommitBridge {
            was_open: true,
            flush_edit_on_close: Some("Flushed Word Edit".to_string()),
            fail_reopen: false,
            events: RefCell::new(Vec::new()),
        };
        let conflict_err = commit_package_with_bridge(
            &mut pkg_stale,
            &doc_path,
            &doc_path,
            false,
            CommitOptions {
                word_sync: true,
                expected_sha256: Some(pre_sha),
                ..Default::default()
            },
            Some(&flush_bridge),
        )
        .unwrap_err();
        assert_eq!(
            classify_error_exit_code(&conflict_err),
            EXIT_SHA256_CONFLICT
        );
        assert!(
            conflict_err.contains("save_and_close"),
            "unexpected conflict error: {conflict_err}"
        );
        assert_eq!(
            *flush_bridge.events.borrow(),
            vec!["save_and_close", "reopen"]
        );

        let disk_after = DocxPackage::open(&doc_path).unwrap();
        let disk_xml = disk_after.read_part_string("word/document.xml").unwrap();
        assert!(disk_xml.contains("Flushed Word Edit"), "{disk_xml}");
        assert!(!disk_xml.contains("CLI Stale Overwrite"), "{disk_xml}");
    }

    #[test]
    fn pre_write_gate_blocks_malformed_styles_bad_hyperlink_rel_and_broken_footnote_zotero() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_prewrite_gate");
        let dir = _dir_guard.path().to_path_buf();
        let doc_path = dir.join("gate.docx");
        apply_new(
            &doc_path,
            "blank",
            "a4",
            Some("Gate"),
            Some("Tester"),
            false,
        )
        .unwrap();

        let baseline_bytes = std::fs::read(&doc_path).unwrap();

        // (a) Malformed modified word/styles.xml
        {
            let mut pkg = DocxPackage::open(&doc_path).unwrap();
            pkg.set_part_string("word/styles.xml", "<w:styles><w:unclosed>");
            let err = commit_package(
                &mut pkg,
                &doc_path,
                &doc_path,
                false,
                CommitOptions::default(),
            )
            .unwrap_err();
            assert!(
                err.contains("pre-write gate blocked save") && err.contains("word/styles.xml"),
                "unexpected error: {err}"
            );
            assert_eq!(std::fs::read(&doc_path).unwrap(), baseline_bytes);
        }

        // (b) <w:hyperlink> bound to an image relationship Type
        {
            let mut pkg = DocxPackage::open(&doc_path).unwrap();
            let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
            let with_link = doc_xml.replace(
                "</w:body>",
                r#"<w:p><w:hyperlink r:id="rId99"><w:r><w:t>Bad Link</w:t></w:r></w:hyperlink></w:p></w:body>"#,
            );
            pkg.set_part_string("word/document.xml", &with_link);
            let rels_xml = pkg
                .read_part_string("word/_rels/document.xml.rels")
                .unwrap();
            let with_img_rel = rels_xml.replace(
                "</Relationships>",
                r#"<Relationship Id="rId99" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.png"/></Relationships>"#,
            );
            pkg.set_part_string("word/_rels/document.xml.rels", &with_img_rel);
            let err = commit_package(
                &mut pkg,
                &doc_path,
                &doc_path,
                false,
                CommitOptions::default(),
            )
            .unwrap_err();
            assert!(
                err.contains("pre-write gate blocked save") && err.contains("non-hyperlink Type"),
                "unexpected error: {err}"
            );
            assert_eq!(std::fs::read(&doc_path).unwrap(), baseline_bytes);
        }

        // (c) Broken Zotero JSON in modified word/footnotes.xml
        {
            let mut pkg = DocxPackage::open(&doc_path).unwrap();
            let broken_fn = concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:footnote w:id="1"><w:p>"#,
                r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"broken" </w:instrText></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
                r#"<w:r><w:t>[1]</w:t></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
                r#"</w:p></w:footnote></w:footnotes>"#,
            );
            pkg.set_part_string("word/footnotes.xml", broken_fn);
            let err = commit_package(
                &mut pkg,
                &doc_path,
                &doc_path,
                false,
                CommitOptions::default(),
            )
            .unwrap_err();
            assert!(
                err.contains("pre-write gate blocked save") && err.contains("word/footnotes.xml"),
                "unexpected error: {err}"
            );
            assert_eq!(std::fs::read(&doc_path).unwrap(), baseline_bytes);
        }
    }

    #[test]
    fn validate_skips_unreferenced_extra_xml_and_keeps_media_security_audits_accurate() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_selective_val");
        let dir = _dir_guard.path().to_path_buf();

        let path = dir.join("selective.docx");
        apply_new(
            &path,
            "blank",
            "a4",
            Some("Selective"),
            Some("Tester"),
            false,
        )
        .unwrap();

        {
            let mut pkg = DocxPackage::open(&path).unwrap();
            let mut ct = pkg.read_part_string("[Content_Types].xml").unwrap();
            if !ct.contains(r#"Extension="png""#) {
                ct = ct.replace(
                    "</Types>",
                    r#"<Default Extension="png" ContentType="image/png"/></Types>"#,
                );
                pkg.set_part_string("[Content_Types].xml", &ct);
            }

            // Add media parts: one referenced by word/charts/chart1.xml, one unused orphan.
            pkg.set_part_bytes(
                "word/media/chart_used.png",
                b"\x89PNG\r\n\x1a\n\x01\x02".to_vec(),
            );
            pkg.set_part_bytes(
                "word/media/unused_orphan.png",
                b"\x89PNG\r\n\x1a\n\x03\x04".to_vec(),
            );

            // Chart part + its .rels referencing word/media/chart_used.png via ../media/...
            pkg.set_part_string(
                "word/charts/_rels/chart1.xml.rels",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                    r#"<Relationship Id="rIdChartImg" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/chart_used.png"/>"#,
                    r#"</Relationships>"#,
                ),
            );
            pkg.set_part_string(
                "word/charts/chart1.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
                    r#"<a:blip r:embed="rIdChartImg"/>"#,
                    r#"</c:chartSpace>"#,
                ),
            );

            // Unreferenced extra XML parts with truncated UTF-16 bytes: if decoded during validate,
            // decode_xml_bytes_to_string would fail and add part_errors. Skipping them avoids false positives.
            let truncated_utf16 = vec![0xFF, 0xFE, b'<', 0x00, b'w'];
            pkg.try_set_part_bytes("customXml/item1.xml", truncated_utf16.clone())
                .unwrap();
            pkg.set_part_string(
                "customXml/_rels/item1.xml.rels",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                    r#"<Relationship Id="rIdProps" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXmlProps" Target="itemProps1.xml"/>"#,
                    r#"</Relationships>"#,
                ),
            );
            pkg.try_set_part_bytes("word/theme/theme1.xml", truncated_utf16.clone())
                .unwrap();
            pkg.try_set_part_bytes("word/fontTable.xml", truncated_utf16.clone())
                .unwrap();
            pkg.try_set_part_bytes("word/webSettings.xml", truncated_utf16.clone())
                .unwrap();
            pkg.try_set_part_bytes("word/glossary/document.xml", truncated_utf16)
                .unwrap();

            pkg.save_atomic(
                &path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }

        let rep = build_validate_report(&path).unwrap();
        assert!(
            rep.ok,
            "expected validate to skip unreferenced extra XML parts without errors: part_errors={:?}, security={:?}",
            rep.part_errors, rep.security_audit
        );
        assert!(rep.part_errors.is_empty(), "{:?}", rep.part_errors);
        assert_eq!(
            rep.unused_media_parts,
            vec!["word/media/unused_orphan.png".to_string()],
            "chart-referenced media must not be flagged as unused"
        );
        assert!(rep.security_audit.is_clean);

        // Now verify an extra XML part whose .rels has TargetMode="External" IS decoded and audited.
        let ext_path = dir.join("selective_external.docx");
        std::fs::copy(&path, &ext_path).unwrap();
        {
            let mut pkg = DocxPackage::open(&ext_path).unwrap();
            pkg.set_part_string(
                "customXml/_rels/item2.xml.rels",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                    r#"<Relationship Id="rIdExt" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/pixel.png" TargetMode="External"/>"#,
                    r#"</Relationships>"#,
                ),
            );
            pkg.set_part_string(
                "customXml/item2.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<root xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
                    r#"<a:blip r:embed="rIdExt"/>"#,
                    r#"</root>"#,
                ),
            );
            pkg.save_atomic(
                &ext_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }

        let ext_rep = build_validate_report(&ext_path).unwrap();
        assert!(!ext_rep.ok);
        assert!(!ext_rep.security_audit.is_clean);
        assert!(
            ext_rep.security_audit.findings.iter().any(|f| {
                f.kind == wordx_review::SecurityThreatKind::ExternalTrackingLink
                    && f.part == "customXml/item2.xml"
            }),
            "expected security finding from extra XML part with TargetMode=External: {:?}",
            ext_rep.security_audit.findings
        );
    }

    #[test]
    fn check_single_docx_bounded_opens_and_indexes_once_with_identical_results() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_single_pass");
        let dir = _dir_guard.path().to_path_buf();

        let clean_doc = dir.join("clean.docx");
        apply_new(
            &clean_doc,
            "blank",
            "a4",
            Some("Clean"),
            Some("Tester"),
            false,
        )
        .unwrap();

        let warn_doc = dir.join("warn.docx");
        apply_new(
            &warn_doc,
            "blank",
            "a4",
            Some("Warn"),
            Some("Tester"),
            false,
        )
        .unwrap();
        {
            let mut pkg = DocxPackage::open(&warn_doc).unwrap();
            pkg.set_part_string(
                "word/document.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                    r#"<w:p><w:r><w:t>Span 2020-2025 here.</w:t></w:r></w:p>"#,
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
        }

        let sub_doc = dir.join("submission_pii.docx");
        apply_new(
            &sub_doc,
            "blank",
            "a4",
            Some("Submission"),
            Some("Author Name"),
            false,
        )
        .unwrap();

        let bad_styles_doc = dir.join("bad_styles.docx");
        std::fs::copy(&clean_doc, &bad_styles_doc).unwrap();
        {
            let mut pkg = DocxPackage::open(&bad_styles_doc).unwrap();
            pkg.try_set_part_bytes("word/styles.xml", vec![0xFF, 0xFE, b'<', 0x00, b'w'])
                .unwrap();
            pkg.save_atomic(
                &bad_styles_doc,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }

        for file in [&clean_doc, &warn_doc, &sub_doc, &bad_styles_doc] {
            for (profile, fail_on, strict) in [
                (LintProfile::Academic, FailOn::Warning, false),
                (LintProfile::Submission, FailOn::Error, true),
            ] {
                CHECK_SINGLE_DOCX_OPEN_COUNT.with(|c| c.set(0));
                CHECK_SINGLE_DOC_INDEX_COUNT.with(|c| c.set(0));
                let actual = check_single_docx_bounded(file, profile, fail_on, strict);
                let opens = CHECK_SINGLE_DOCX_OPEN_COUNT.with(|c| c.get());
                let indexes = CHECK_SINGLE_DOC_INDEX_COUNT.with(|c| c.get());
                assert_eq!(
                    opens,
                    1,
                    "expected 1 DocxPackage::open for {}",
                    file.display()
                );
                assert_eq!(
                    indexes,
                    1,
                    "expected 1 DocumentIndex::parse for {}",
                    file.display()
                );

                // Reference calculation via independent build_validate_report + build_lint_issues.
                let ref_val = build_validate_report(file).unwrap();
                let ref_validate_errors = usize::from(!ref_val.ignorable_ok)
                    + ref_val.citation_report.errors.len()
                    + ref_val.broken_hyperlinks.len()
                    + ref_val.bookmark_errors.len()
                    + ref_val.part_errors.len()
                    + ref_val.duplicate_zip_entries.len()
                    + ref_val.duplicate_docpr_ids.len()
                    + ref_val
                        .security_audit
                        .findings
                        .iter()
                        .filter(|f| f.kind != wordx_review::SecurityThreatKind::OleEmbedding)
                        .count();
                let ref_validate_warnings =
                    ref_val.warnings.len() + ref_val.zotero_track_changes_hazards.len();
                let ref_validate_ok = ref_val.ok && (!strict || ref_validate_warnings == 0);

                let ref_pkg = DocxPackage::open(file).unwrap();
                match build_lint_issues(&ref_pkg, profile) {
                    Ok(issues) => {
                        let ref_lint_errors = issues
                            .iter()
                            .filter(|i| i.severity == LintSeverity::Error)
                            .count();
                        let ref_lint_warnings = issues
                            .iter()
                            .filter(|i| i.severity == LintSeverity::Warning)
                            .count();
                        let ref_passed =
                            ref_validate_ok && !lint_exceeds_threshold(&issues, fail_on);
                        let ref_status = if ref_passed { "passed" } else { "failed" };

                        assert_eq!(actual.path, file.display().to_string());
                        assert_eq!(actual.status, ref_status);
                        assert_eq!(actual.validate_ok, ref_validate_ok);
                        assert_eq!(actual.validate_errors, ref_validate_errors);
                        assert_eq!(actual.validate_warnings, ref_validate_warnings);
                        assert_eq!(actual.lint_errors, ref_lint_errors);
                        assert_eq!(actual.lint_warnings, ref_lint_warnings);
                        assert_eq!(actual.error, None);
                    }
                    Err(ref_err) => {
                        assert_eq!(actual.path, file.display().to_string());
                        assert_eq!(actual.status, "runtime_error");
                        assert_eq!(actual.validate_ok, ref_validate_ok);
                        assert_eq!(actual.validate_errors, ref_validate_errors);
                        assert_eq!(actual.validate_warnings, ref_validate_warnings);
                        assert_eq!(actual.lint_errors, 0);
                        assert_eq!(actual.lint_warnings, 0);
                        assert_eq!(actual.error.as_deref(), Some(ref_err.as_str()));
                    }
                }
            }
        }
    }

    #[test]
    fn validate_checks_rels_revs_para_ids_links_and_bookmarks_across_notes_headers_footers() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_multipart_val");
        let dir = _dir_guard.path().to_path_buf();

        let bad_path = dir.join("multipart_bad.docx");
        apply_new(
            &bad_path,
            "blank",
            "a4",
            Some("Multi"),
            Some("Tester"),
            false,
        )
        .unwrap();
        {
            let mut pkg = DocxPackage::open(&bad_path).unwrap();
            pkg.set_part_string(
                "word/_rels/footnotes.xml.rels",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                    r#"<Relationship Id="rIdOkFn" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/fn" TargetMode="External"/>"#,
                    r#"</Relationships>"#,
                ),
            );
            pkg.set_part_string(
                "word/footnotes.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">"#,
                    r#"<w:footnote w:id="1"><w:p w14:paraId="80000001">"#,
                    r#"<w:ins w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>a</w:t></w:r></w:ins>"#,
                    r#"<w:del w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>b</w:delText></w:r></w:del>"#,
                    r#"<w:hyperlink r:id="rIdOkFn"><w:r><w:t>ok</w:t></w:r></w:hyperlink>"#,
                    r#"<w:hyperlink r:id="rIdMissingFnLink"><w:r><w:t>broken fn</w:t></w:r></w:hyperlink>"#,
                    r#"<w:r><w:drawing><a:blip r:embed="rIdMissingFnEmbed"/></w:drawing></w:r>"#,
                    r#"<w:bookmarkStart w:id="10" w:name="fn_unpaired"/>"#,
                    r#"</w:p></w:footnote></w:footnotes>"#,
                ),
            );
            pkg.set_part_string(
                "word/endnotes.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:endnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">"#,
                    r#"<w:endnote w:id="1"><w:p w14:paraId="ZZZZ">"#,
                    r#"<w:ins w:id="2" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>a</w:t></w:r></w:ins>"#,
                    r#"<w:ins w:id="2" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>b</w:t></w:r></w:ins>"#,
                    r#"<w:hyperlink r:id="rIdMissingEnLink"><w:r><w:t>broken en</w:t></w:r></w:hyperlink>"#,
                    r#"<w:bookmarkEnd w:id="20"/>"#,
                    r#"</w:p></w:endnote></w:endnotes>"#,
                ),
            );
            pkg.set_part_string(
                "word/header1.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">"#,
                    r#"<w:p w14:paraId="00000000">"#,
                    r#"<w:ins w:id="3" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>a</w:t></w:r></w:ins>"#,
                    r#"<w:ins w:id="3" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>b</w:t></w:r></w:ins>"#,
                    r#"<w:hyperlink r:id="rIdMissingHdrLink"><w:r><w:t>broken hdr</w:t></w:r></w:hyperlink>"#,
                    r#"<w:r><w:drawing><a:blip r:link="rIdMissingHdrImg"/></w:drawing></w:r>"#,
                    r#"<w:bookmarkStart w:id="30" w:name="h1"/><w:bookmarkEnd w:id="30"/>"#,
                    r#"<w:bookmarkStart w:id="30" w:name="h2"/><w:bookmarkEnd w:id="30"/>"#,
                    r#"</w:p></w:hdr>"#,
                ),
            );
            pkg.set_part_string(
                "word/footer1.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">"#,
                    r#"<w:p w14:paraId="90000000">"#,
                    r#"<w:del w:id="4" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>x</w:delText></w:r></w:del>"#,
                    r#"<w:del w:id="4" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>y</w:delText></w:r></w:del>"#,
                    r#"<w:hyperlink r:id="rIdMissingFtrLink"><w:r><w:t>broken ftr</w:t></w:r></w:hyperlink>"#,
                    r#"<w:r><w:drawing><a:blip r:embed="rIdMissingFtrEmbed"/></w:drawing></w:r>"#,
                    r#"<w:bookmarkStart w:id="40" w:name="f_unpaired"/>"#,
                    r#"</w:p></w:ftr>"#,
                ),
            );
            pkg.save_atomic(
                &bad_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }

        let bad_rep = build_validate_report(&bad_path).unwrap();
        assert!(!bad_rep.ok);
        let part_errs = bad_rep.part_errors.join("\n");
        assert!(
            part_errs.contains("word/footnotes.xml: missing relationship Id 'rIdMissingFnEmbed' in word/_rels/footnotes.xml.rels"),
            "{part_errs}"
        );
        assert!(
            !part_errs.contains("rIdOkFn"),
            "valid rIdOkFn in footnotes.xml.rels should not be flagged: {part_errs}"
        );
        assert!(
            part_errs.contains("word/footnotes.xml: duplicate revision w:id='1'"),
            "{part_errs}"
        );
        assert!(
            part_errs.contains("word/footnotes.xml: invalid w14:paraId='80000001'"),
            "{part_errs}"
        );
        assert!(
            part_errs.contains("word/endnotes.xml: missing relationship Id 'rIdMissingEnLink' in word/_rels/endnotes.xml.rels"),
            "{part_errs}"
        );
        assert!(
            part_errs.contains("word/endnotes.xml: duplicate revision w:id='2'"),
            "{part_errs}"
        );
        assert!(
            part_errs.contains("word/endnotes.xml: non-hex w14:paraId='ZZZZ'"),
            "{part_errs}"
        );
        assert!(
            part_errs.contains("word/header1.xml: missing relationship Id 'rIdMissingHdrImg' in word/_rels/header1.xml.rels"),
            "{part_errs}"
        );
        assert!(
            part_errs.contains("word/header1.xml: duplicate revision w:id='3'"),
            "{part_errs}"
        );
        assert!(
            part_errs.contains("word/header1.xml: invalid w14:paraId='00000000'"),
            "{part_errs}"
        );
        assert!(
            part_errs.contains("word/footer1.xml: missing relationship Id 'rIdMissingFtrEmbed' in word/_rels/footer1.xml.rels"),
            "{part_errs}"
        );
        assert!(
            part_errs.contains("word/footer1.xml: duplicate revision w:id='4'"),
            "{part_errs}"
        );
        assert!(
            part_errs.contains("word/footer1.xml: invalid w14:paraId='90000000'"),
            "{part_errs}"
        );

        let link_reasons: Vec<&str> = bad_rep
            .broken_hyperlinks
            .iter()
            .map(|h| h.reason.as_str())
            .collect();
        assert!(
            link_reasons
                .iter()
                .any(|r| r.contains("word/footnotes.xml") && r.contains("rIdMissingFnLink")),
            "{link_reasons:?}"
        );
        assert!(
            link_reasons
                .iter()
                .any(|r| r.contains("word/endnotes.xml") && r.contains("rIdMissingEnLink")),
            "{link_reasons:?}"
        );
        assert!(
            link_reasons
                .iter()
                .any(|r| r.contains("word/header1.xml") && r.contains("rIdMissingHdrLink")),
            "{link_reasons:?}"
        );
        assert!(
            link_reasons
                .iter()
                .any(|r| r.contains("word/footer1.xml") && r.contains("rIdMissingFtrLink")),
            "{link_reasons:?}"
        );

        let bm_msgs: Vec<&str> = bad_rep
            .bookmark_errors
            .iter()
            .map(|b| b.message.as_str())
            .collect();
        assert!(
            bm_msgs
                .iter()
                .any(|m| m.contains("word/footnotes.xml") && m.contains("fn_unpaired")),
            "{bm_msgs:?}"
        );
        assert!(
            bm_msgs
                .iter()
                .any(|m| m.contains("word/endnotes.xml") && m.contains("unpaired")),
            "{bm_msgs:?}"
        );
        assert!(
            bm_msgs
                .iter()
                .any(|m| m.contains("word/header1.xml") && m.contains("duplicate")),
            "{bm_msgs:?}"
        );
        assert!(
            bm_msgs
                .iter()
                .any(|m| m.contains("word/footer1.xml") && m.contains("f_unpaired")),
            "{bm_msgs:?}"
        );

        // Clean multi-part counterpart with declared .rels, distinct rev w:ids, valid paraIds, paired bookmarks.
        let good_path = dir.join("multipart_good.docx");
        apply_new(
            &good_path,
            "blank",
            "a4",
            Some("MultiGood"),
            Some("Tester"),
            false,
        )
        .unwrap();
        {
            let mut pkg = DocxPackage::open(&good_path).unwrap();
            let rels_tpl = concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rIdLink1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/" TargetMode="External"/>"#,
                r#"</Relationships>"#,
            );
            for rp in [
                "word/_rels/footnotes.xml.rels",
                "word/_rels/endnotes.xml.rels",
                "word/_rels/header1.xml.rels",
                "word/_rels/footer1.xml.rels",
            ] {
                pkg.set_part_string(rp, rels_tpl);
            }
            pkg.set_part_string(
                "word/footnotes.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">"#,
                    r#"<w:footnote w:id="1"><w:p w14:paraId="00000010"><w:ins w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"><w:hyperlink r:id="rIdLink1"><w:r><w:t>fn</w:t></w:r></w:hyperlink></w:ins><w:bookmarkStart w:id="1" w:name="fn_ok"/><w:bookmarkEnd w:id="1"/></w:p></w:footnote></w:footnotes>"#,
                ),
            );
            pkg.set_part_string(
                "word/endnotes.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:endnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">"#,
                    r#"<w:endnote w:id="1"><w:p w14:paraId="00000020"><w:ins w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"><w:hyperlink r:id="rIdLink1"><w:r><w:t>en</w:t></w:r></w:hyperlink></w:ins><w:bookmarkStart w:id="1" w:name="en_ok"/><w:bookmarkEnd w:id="1"/></w:p></w:endnote></w:endnotes>"#,
                ),
            );
            pkg.set_part_string(
                "word/header1.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">"#,
                    r#"<w:p w14:paraId="00000030"><w:ins w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"><w:hyperlink r:id="rIdLink1"><w:r><w:t>hdr</w:t></w:r></w:hyperlink></w:ins><w:bookmarkStart w:id="1" w:name="hdr_ok"/><w:bookmarkEnd w:id="1"/></w:p></w:hdr>"#,
                ),
            );
            pkg.set_part_string(
                "word/footer1.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">"#,
                    r#"<w:p w14:paraId="00000040"><w:ins w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"><w:hyperlink r:id="rIdLink1"><w:r><w:t>ftr</w:t></w:r></w:hyperlink></w:ins><w:bookmarkStart w:id="1" w:name="ftr_ok"/><w:bookmarkEnd w:id="1"/></w:p></w:ftr>"#,
                ),
            );
            pkg.save_atomic(
                &good_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }
        let good_rep = build_validate_report(&good_path).unwrap();
        assert!(
            good_rep.ok,
            "expected valid multi-part docx to pass: part_errors={:?}, broken_hyperlinks={:?}, bookmark_errors={:?}",
            good_rep.part_errors, good_rep.broken_hyperlinks, good_rep.bookmark_errors
        );
    }

    #[test]
    fn validate_and_lint_detect_word_for_windows_refusal_triggers() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_win_refusal");
        let dir = _dir_guard.path().to_path_buf();

        let bad_path = dir.join("win_refusal.docx");
        apply_new(
            &bad_path,
            "blank",
            "a4",
            Some("WinRefusal"),
            Some("Tester"),
            false,
        )
        .unwrap();
        {
            let mut pkg = DocxPackage::open(&bad_path).unwrap();
            pkg.set_part_string(
                "word/document.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                    r#"<w:sdt><w:sdtPr><w:id w:val="1"/></w:sdtPr><w:sdtContent>"#,
                    r#"<w:p><w:sdt><w:sdtPr><w:id w:val="2"/></w:sdtPr><w:sdtContent><w:r><w:t>Nested</w:t></w:r></w:sdtContent></w:sdt></w:p>"#,
                    r#"</w:sdtContent></w:sdt>"#,
                    r#"<w:sectPr><w:endnotePr><w:numFmt w:val="lowerRoman"/></w:endnotePr></w:sectPr>"#,
                    r#"</w:body></w:document>"#,
                ),
            );
            pkg.set_part_string(
                "word/settings.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                    r#"<w:footnotePr><w:numFmt w:val="decimal"/></w:footnotePr>"#,
                    r#"</w:settings>"#,
                ),
            );
            pkg.set_part_string(
                "docProps/custom.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">"#,
                    r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="_MarkAsFinal"><vt:bool>true</vt:bool></property>"#,
                    r#"</Properties>"#,
                ),
            );
            pkg.set_part_string(
                "word/numbering.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                    r#"<w:numPicBullet w:numPicBulletId="0"/><w:numPicBullet w:numPicBulletId="1"/>"#,
                    r#"</w:numbering>"#,
                ),
            );
            pkg.save_atomic(
                &bad_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }

        let val_rep = build_validate_report(&bad_path).unwrap();
        assert!(!val_rep.ok);
        let errs = val_rep.part_errors.join("\n");
        assert!(errs.contains("word/footnotes.xml is missing"), "{errs}");
        assert!(errs.contains("word/endnotes.xml is missing"), "{errs}");
        assert!(errs.contains("_MarkAsFinal=true"), "{errs}");
        assert!(
            errs.contains("nested <w:sdt> inside <w:sdtContent>"),
            "{errs}"
        );

        let pkg = DocxPackage::open(&bad_path).unwrap();
        let lint_issues = build_lint_issues(&pkg, LintProfile::General).unwrap();
        assert_eq!(
            lint_issues
                .iter()
                .filter(|i| i.code == "WIN_MISSING_NOTES_PART")
                .count(),
            2,
            "{lint_issues:?}"
        );
        assert_eq!(
            lint_issues
                .iter()
                .filter(|i| i.code == "WIN_MARK_FINAL_PIC_BULLET")
                .count(),
            1,
            "{lint_issues:?}"
        );
        assert_eq!(
            lint_issues
                .iter()
                .filter(|i| i.code == "WIN_NESTED_SDT")
                .count(),
            1,
            "{lint_issues:?}"
        );
    }

    #[test]
    fn cmd_template_fill_decodes_bom_and_utf16_json_data() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_tmpl_bom");
        let dir = _dir_guard.path().to_path_buf();

        let src_path = dir.join("tmpl.docx");
        apply_new(
            &src_path,
            "blank",
            "a4",
            Some("Tmpl"),
            Some("Tester"),
            false,
        )
        .unwrap();
        {
            let mut pkg = DocxPackage::open(&src_path).unwrap();
            pkg.set_part_string(
                "word/document.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                    r#"<w:p><w:r><w:t>Author: {{author_name}}</w:t></w:r></w:p>"#,
                    r#"<w:sectPr/></w:body></w:document>"#,
                ),
            );
            pkg.save_atomic(
                &src_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }

        let json_payload = r#"{"author_name":"Dr. Müller — α"}"#;
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(json_payload.as_bytes());

        let mut utf16_le = vec![0xFF, 0xFE];
        for u in json_payload.encode_utf16() {
            utf16_le.extend_from_slice(&u.to_le_bytes());
        }

        let mut utf16_be = vec![0xFE, 0xFF];
        for u in json_payload.encode_utf16() {
            utf16_be.extend_from_slice(&u.to_be_bytes());
        }

        for (tag, bytes) in [
            ("utf8bom", utf8_bom),
            ("utf16le", utf16_le),
            ("utf16be", utf16_be),
        ] {
            let data_path = dir.join(format!("{tag}.json"));
            let out_path = dir.join(format!("out_{tag}.docx"));
            std::fs::write(&data_path, bytes).unwrap();
            cmd_template_fill(
                &src_path,
                Some(&out_path),
                &data_path,
                true,
                false,
                false,
                "Tester",
                false,
                CommitOptions::default(),
                false,
            )
            .unwrap();

            let filled_pkg = DocxPackage::open(&out_path).unwrap();
            let filled_doc = filled_pkg.read_part_string("word/document.xml").unwrap();
            assert_eq!(
                DocumentIndex::parse(&filled_doc).unwrap().paragraphs[0].final_text,
                "Author: Dr. Müller — α"
            );
            let val = build_validate_report(&out_path).unwrap();
            assert!(val.ok, "{tag} failed validate: {:?}", val.part_errors);
        }
    }

    #[test]
    fn undo_cli_restores_session_backup_with_dry_run_if_match_and_word_sync() {
        use std::cell::RefCell;
        use wordx_bridge::{BridgeError, FieldSyncBridgeReport, PageLine};

        struct MockUndoBridge {
            was_open: bool,
            events: RefCell<Vec<String>>,
        }

        impl WordBridge for MockUndoBridge {
            fn is_live(&self) -> bool {
                true
            }

            fn save_and_close(&self, doc_path: &Path) -> Result<bool, BridgeError> {
                self.events
                    .borrow_mut()
                    .push(format!("save_and_close:{}", doc_path.display()));
                Ok(self.was_open)
            }

            fn reopen(&self, doc_path: &Path) -> Result<(), BridgeError> {
                self.events
                    .borrow_mut()
                    .push(format!("reopen:{}", doc_path.display()));
                Ok(())
            }

            fn locate_phrase(
                &self,
                _doc_path: &Path,
                _phrase: &str,
            ) -> Result<Option<PageLine>, BridgeError> {
                Err(BridgeError::UnsupportedPlatform)
            }

            fn export_pdf(&self, _doc_path: &Path, _out_pdf: &Path) -> Result<(), BridgeError> {
                Err(BridgeError::UnsupportedPlatform)
            }

            fn sync_fields(&self, _doc_path: &Path) -> Result<FieldSyncBridgeReport, BridgeError> {
                Err(BridgeError::UnsupportedPlatform)
            }
        }

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_undo");
        let dir = _dir_guard.path();
        let doc_path = dir.join("manuscript.docx");

        apply_new(
            &doc_path,
            "blank",
            "a4",
            Some("Version One"),
            Some("Tester"),
            false,
        )
        .unwrap();
        let v1_bytes = std::fs::read(&doc_path).unwrap();
        let v1_sha = sha256_file_hex(&doc_path).unwrap();

        // Commit an edit with session_backup = true so *.backup_session.docx is created.
        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        pkg.set_part_string(
            "word/document.xml",
            &doc_xml.replace("Version One", "Version Two"),
        );
        let save_rep = commit_package(
            &mut pkg,
            &doc_path,
            &doc_path,
            false,
            CommitOptions {
                session_backup: true,
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap();
        assert!(save_rep.backup_path.is_some());
        let v2_bytes = std::fs::read(&doc_path).unwrap();
        let v2_sha = sha256_file_hex(&doc_path).unwrap();
        assert_ne!(v1_bytes, v2_bytes);

        // 1. Dry-run validates without mutating target or calling WordBridge.
        let bridge_dry = MockUndoBridge {
            was_open: true,
            events: RefCell::new(Vec::new()),
        };
        let dry_rep =
            apply_undo_with_bridge(&doc_path, Some(&v2_sha), true, true, Some(&bridge_dry))
                .unwrap();
        assert!(dry_rep.dry_run);
        assert!(!dry_rep.word_reopened);
        assert_eq!(dry_rep.backup_sha256, v1_sha);
        assert_eq!(
            dry_rep.target_sha256_before.as_deref(),
            Some(v2_sha.as_str())
        );
        assert_eq!(dry_rep.target_sha256_after, None);
        assert!(bridge_dry.events.borrow().is_empty());
        assert_eq!(std::fs::read(&doc_path).unwrap(), v2_bytes);

        // 2. Mismatched --if-match fails cleanly with exit code 3 and leaves target untouched.
        let bad_sha = "0000000000000000000000000000000000000000000000000000000000000000";
        let err = apply_undo_with_bridge(&doc_path, Some(bad_sha), false, false, None).unwrap_err();
        assert_eq!(classify_error_exit_code(&err), EXIT_SHA256_CONFLICT);
        assert_eq!(std::fs::read(&doc_path).unwrap(), v2_bytes);

        // 3. Live restore with --word-sync closes Word, restores v1, keeps backup, and reopens.
        let bridge_live = MockUndoBridge {
            was_open: true,
            events: RefCell::new(Vec::new()),
        };
        let live_rep =
            apply_undo_with_bridge(&doc_path, Some(&v2_sha), false, true, Some(&bridge_live))
                .unwrap();
        assert!(!live_rep.dry_run);
        assert!(live_rep.word_reopened);
        assert_eq!(
            live_rep.target_sha256_after.as_deref(),
            Some(v1_sha.as_str())
        );
        assert_eq!(std::fs::read(&doc_path).unwrap(), v1_bytes);
        let backup_path = wordx_pkg::session_backup_path(&doc_path);
        assert!(backup_path.exists());
        assert_eq!(
            *bridge_live.events.borrow(),
            vec![
                format!("save_and_close:{}", doc_path.display()),
                format!("reopen:{}", doc_path.display()),
            ]
        );
    }

    #[test]
    fn read_section_inline_tables_notes_comments_and_search_section() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_read_section_search");
        let dir = _dir_guard.path();
        let doc_path = dir.join("read_sec.docx");
        apply_new(&doc_path, "blank", "a4", None, None, true).unwrap();

        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        let ct = pkg.read_part_string("[Content_Types].xml").unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            &ct.replace(
                "</Types>",
                r#"<Override PartName="/word/footnotes.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footnotes+xml"/><Override PartName="/word/comments.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml"/></Types>"#,
            ),
        );
        let rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            &rels.replace(
                "</Relationships>",
                r#"<Relationship Id="rId30" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes" Target="footnotes.xml"/><Relationship Id="rId31" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="comments.xml"/></Relationships>"#,
            ),
        );
        pkg.set_part_string(
            "word/footnotes.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:footnote w:id="1"><w:p><w:r><w:t>Intro note detail.</w:t></w:r></w:p></w:footnote>"#,
                r#"</w:footnotes>"#,
            ),
        );
        pkg.set_part_string(
            "word/comments.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:comment w:id="7" w:author="Rev1" w:date="2026-10-01T00:00:00Z" w:initials="R1"><w:p><w:r><w:t>Clarify intro claim.</w:t></w:r></w:p></w:comment>"#,
                r#"</w:comments>"#,
            ),
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">"#,
                r#"<w:body>"#,
                r#"<w:p w14:paraId="11111111"><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Introduction</w:t></w:r></w:p>"#,
                r#"<w:p w14:paraId="22222222"><w:commentRangeStart w:id="7"/><w:r><w:t>Intro signal text</w:t></w:r><w:r><w:footnoteReference w:id="1"/></w:r><w:commentRangeEnd w:id="7"/><w:r><w:commentReference w:id="7"/></w:r></w:p>"#,
                r#"<w:p w14:paraId="33333333"><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Methods</w:t></w:r></w:p>"#,
                r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr>"#,
                r#"<w:tr><w:tc><w:p><w:r><w:t>C</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>D</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                r#"<w:p w14:paraId="44444444"><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Results</w:t></w:r></w:p>"#,
                r#"<w:p w14:paraId="55555555"><w:r><w:t>Results signal text</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(
            &mut pkg,
            &doc_path,
            &doc_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        let disk_pkg = DocxPackage::open(&doc_path).unwrap();
        let doc_xml = disk_pkg.read_part_string("word/document.xml").unwrap();
        let idx = DocumentIndex::parse(&doc_xml).unwrap();

        // 1. Introduction with notes + comments
        let (intro_page, _, _) = build_read_page(
            &disk_pkg,
            &doc_xml,
            &idx,
            ReadView::Final,
            &ReadSliceOptions {
                section: Some("Introduction"),
                include_notes: true,
                include_comments: true,
                ..Default::default()
            },
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(intro_page.items.len(), 2);
        assert_eq!(intro_page.items[1].para_id.as_deref(), Some("22222222"));
        assert!(intro_page.items[1].has_comments);
        assert_eq!(intro_page.items[1].notes, vec!["[fn1] Intro note detail."]);
        assert_eq!(
            intro_page.items[1].comments,
            vec!["[c7 @Rev1] Clarify intro claim."]
        );

        // 2. Methods with inline_tables collapses 4 cell paragraphs into 2 row entries
        let (methods_page, _, _) = build_read_page(
            &disk_pkg,
            &doc_xml,
            &idx,
            ReadView::Final,
            &ReadSliceOptions {
                section: Some("Methods"),
                inline_tables: true,
                ..Default::default()
            },
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(methods_page.items.len(), 3);
        assert_eq!(methods_page.items[0].text, "Methods");
        assert_eq!(methods_page.items[1].text, "| A | B |");
        assert_eq!(methods_page.items[2].text, "| C | D |");
        assert_eq!(methods_page.items[1].table_idx, Some(0));
        assert_eq!(methods_page.items[1].row_idx, Some(0));
        assert_eq!(methods_page.items[1].col_idx, None);

        // 3. Conflicting range + section fails cleanly
        let err = build_read_page(
            &disk_pkg,
            &doc_xml,
            &idx,
            ReadView::Final,
            &ReadSliceOptions {
                range: Some("p0..p1"),
                section: Some("Results"),
                ..Default::default()
            },
            None,
            None,
            None,
            None,
        )
        .unwrap_err();
        assert!(err.contains("conflicts with section"));

        // 4. Search scoped to --section Results only hits Results
        let hits = search_docx_parts_with_section(
            &disk_pkg,
            Some((&doc_xml, &idx)),
            None,
            Some("Results"),
            "signal",
            false,
            ReadView::Final,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].text, "Results signal text");
    }

    #[test]
    fn stats_body_only_and_new_from_md_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_new_md_stats");
        let dir = _dir_guard.path();
        let md_path = dir.join("draft.md");
        let docx_path = dir.join("draft.docx");

        let md = concat!(
            "---\n",
            "title: Synthetic Climate Paper\n",
            "author: Research Team\n",
            "keywords: circulation, tropics\n",
            "---\n\n",
            "# Introduction\n\n",
            "Alpha beta gamma delta[^fn1].\n\n",
            "> [!IMPORTANT] Key assumption\n",
            "> Steady boundary forcing.\n\n",
            "- [x] Task one\n",
            "- [ ] Task two\n\n",
            "| ColA | ColB |\n",
            "| :--- | ---: |\n",
            "| x1 | 42 |\n\n",
            "Figure 1: Schematic caption excluded from body-only.\n\n",
            "# References\n\n",
            "1. Doe, J. (2024). Journal of Tests.\n\n",
            "[^fn1]: Footnote body text.\n",
        );
        std::fs::write(&md_path, md).unwrap();

        let new_rep = apply_new_from_md(
            &docx_path,
            Some(&md_path),
            None,
            "blank",
            "a4",
            None,
            None,
            false,
        )
        .unwrap();
        let md_meta = new_rep.markdown.unwrap();
        assert!(md_meta.footnotes_inserted >= 1);
        assert!(md_meta.callouts_inserted >= 1);
        assert!(md_meta.task_items_inserted >= 2);

        let pkg = DocxPackage::open(&docx_path).unwrap();
        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        let idx = DocumentIndex::parse(&doc_xml).unwrap();
        assert!(!idx.paragraphs.last().unwrap().plain_text.trim().is_empty());
        let core_xml = pkg.read_part_string("docProps/core.xml").unwrap();
        assert!(core_xml.contains("Synthetic Climate Paper"));
        assert!(core_xml.contains("Research Team"));
        let val = build_validate_report(&docx_path).unwrap();
        assert!(val.ok, "expected valid new --from-md docx: {val:?}");

        let (full_stats, _) = build_stats_report_with_filter(
            &pkg,
            &StatsOptions::default(),
            Some(&StatsFilterOptions::default()),
        )
        .unwrap();
        let (body_stats, body_meta) = build_stats_report_with_filter(
            &pkg,
            &StatsOptions::default(),
            Some(&StatsFilterOptions {
                body_only: true,
                ..Default::default()
            }),
        )
        .unwrap();
        assert!(body_stats.total_words_equivalent < full_stats.total_words_equivalent);
        let bm = body_meta.unwrap();
        assert!(bm.excluded_paragraphs >= 2);
        assert!(bm.excluded_words > 0);
    }

    #[test]
    fn cite_unlink_strips_zotero_bref_bookmarks_and_custom_prefs() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cite_unlink_full");
        let dir = _dir_guard.path();
        let doc_path = dir.join("cited.docx");
        apply_new(
            &doc_path,
            "blank",
            "a4",
            Some("Unlink"),
            Some("Author"),
            true,
        )
        .unwrap();

        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        let ct = pkg.read_part_string("[Content_Types].xml").unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            &ct.replace(
                "</Types>",
                r#"<Override PartName="/docProps/custom.xml" ContentType="application/vnd.openxmlformats-officedocument.custom-properties+xml"/></Types>"#,
            ),
        );
        let root_rels = pkg.read_part_string("_rels/.rels").unwrap();
        pkg.set_part_string(
            "_rels/.rels",
            &root_rels.replace(
                "</Relationships>",
                r#"<Relationship Id="rIdCustom" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/custom-properties" Target="docProps/custom.xml"/></Relationships>"#,
            ),
        );
        pkg.set_part_string(
            "docProps/custom.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">"#,
                r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="ZOTERO_PREF_1"><vt:lpwstr>&lt;data data-version="3"/&gt;</vt:lpwstr></property>"#,
                r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="3" name="KeepOtherProp"><vt:lpwstr>ok</vt:lpwstr></property>"#,
                r#"</Properties>"#,
            ),
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                r#"<w:r><w:t xml:space="preserve">Claim</w:t></w:r>"#,
                r#"<w:bookmarkStart w:id="10" w:name="ZOTERO_BREF_abc123"/>"#,
                r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1","citationItems":[{"id":1,"uris":["http://zotero.org/users/1/items/KEY1"]}]} </w:instrText></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
                r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
                r#"<w:bookmarkEnd w:id="10"/>"#,
                r#"<w:r><w:t>.</w:t></w:r>"#,
                r#"</w:p><w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(
            &mut pkg,
            &doc_path,
            &doc_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        let mut pkg_mut = DocxPackage::open(&doc_path).unwrap();
        let rep = apply_cite_unlink(&mut pkg_mut, UnlinkScope::Zotero).unwrap();
        assert_eq!(rep.fields_unlinked, 1);
        assert_eq!(rep.bookmarks_unlinked, 1);
        assert_eq!(rep.prefs_removed, 1);
        commit_package(
            &mut pkg_mut,
            &doc_path,
            &doc_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        let clean_pkg = DocxPackage::open(&doc_path).unwrap();
        let doc_xml = clean_pkg.read_part_string("word/document.xml").unwrap();
        assert!(!doc_xml.contains("ZOTERO_BREF_"));
        assert!(!doc_xml.contains("ADDIN ZOTERO_ITEM"));
        assert!(doc_xml.contains(r#"<w:vertAlign w:val="superscript"/>"#));
        let idx = DocumentIndex::parse(&doc_xml).unwrap();
        assert_eq!(idx.paragraphs[0].final_text, "Claim1.");
        let custom_xml = clean_pkg.read_part_string("docProps/custom.xml").unwrap();
        assert!(!custom_xml.contains("ZOTERO_PREF_"));
        assert!(custom_xml.contains("KeepOtherProp"));
        let val = build_validate_report(&doc_path).unwrap();
        assert!(val.ok, "expected valid docx after unlink: {val:?}");

        // Second pass is zero-touch
        let mut pkg_noop = DocxPackage::open(&doc_path).unwrap();
        let rep2 = apply_cite_unlink(&mut pkg_noop, UnlinkScope::Zotero).unwrap();
        assert_eq!(rep2, UnlinkFullReport::default());
        assert!(pkg_noop.modified_part_names().is_empty());
    }

    #[test]
    fn parse_range_supports_dotdot_and_hyphen_inclusive_forms() {
        assert_eq!(parse_range(Some("p157..p186"), 200).unwrap(), (157, 187));
        assert_eq!(parse_range(Some("157..186"), 200).unwrap(), (157, 187));
        assert_eq!(parse_range(Some("p10.."), 25).unwrap(), (10, 25));
        assert_eq!(parse_range(Some("..p10"), 25).unwrap(), (0, 11));
        assert_eq!(parse_range(Some("p157-p186"), 200).unwrap(), (157, 187));
        assert_eq!(parse_range(Some("157-186"), 200).unwrap(), (157, 187));
        assert_eq!(parse_range(Some("p1-p3"), 10).unwrap(), (1, 4));
        assert_eq!(parse_range(Some("p5"), 10).unwrap(), (5, 6));

        for bad in [
            "", "..", "-1", "p10-", "-p10", "p10-p5", "p1..foo", "p1-p2-p3",
        ] {
            let err = parse_range(Some(bad), 20).unwrap_err();
            assert!(
                err.contains("p0..p10 or p0-p10"),
                "expected syntax hint for '{bad}', got '{err}'"
            );
        }
    }

    #[test]
    fn legacy_compatibility_mode_warning_is_non_blocking_on_word_sync() {
        use wordx_bridge::{BridgeError, FieldSyncBridgeReport, PageLine, WordBridge};

        struct OkBridge;
        impl WordBridge for OkBridge {
            fn is_live(&self) -> bool {
                true
            }
            fn save_and_close(&self, _doc_path: &Path) -> Result<bool, BridgeError> {
                Ok(false)
            }
            fn reopen(&self, _doc_path: &Path) -> Result<(), BridgeError> {
                Ok(())
            }
            fn locate_phrase(
                &self,
                _doc_path: &Path,
                _phrase: &str,
            ) -> Result<Option<PageLine>, BridgeError> {
                Err(BridgeError::UnsupportedPlatform)
            }
            fn export_pdf(&self, _doc_path: &Path, _out_pdf: &Path) -> Result<(), BridgeError> {
                Err(BridgeError::UnsupportedPlatform)
            }
            fn sync_fields(&self, _doc_path: &Path) -> Result<FieldSyncBridgeReport, BridgeError> {
                Err(BridgeError::UnsupportedPlatform)
            }
        }

        let legacy_11 = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="11"/></w:compat></w:settings>"#;
        let modern_15 = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="15"/></w:compat></w:settings>"#;
        let modern_12 = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="12"/></w:compat></w:settings>"#;
        assert_eq!(detect_legacy_compatibility_mode(legacy_11), Some(11));
        assert_eq!(detect_legacy_compatibility_mode(modern_12), None);
        assert_eq!(detect_legacy_compatibility_mode(modern_15), None);

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_legacy_compat");
        let dir = _dir_guard.path();
        let doc_path = dir.join("legacy.docx");
        apply_new(
            &doc_path,
            "blank",
            "a4",
            Some("LegacyCompat"),
            Some("Tester"),
            false,
        )
        .unwrap();

        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        pkg.set_part_string(
            "word/settings.xml",
            &format!(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>{legacy_11}"#),
        );
        let warn = legacy_word_sync_compat_warning(&pkg).expect("expected legacy compat warning");
        assert!(warn.contains("compatibilityMode=11"), "{warn}");
        assert!(warn.contains("Word 2003"), "{warn}");

        let bridge = OkBridge;
        let saved = commit_package_with_bridge(
            &mut pkg,
            &doc_path,
            &doc_path,
            false,
            CommitOptions {
                word_sync: true,
                ..Default::default()
            },
            Some(&bridge),
        )
        .unwrap();
        assert!(saved.is_some());
    }

    #[test]
    fn parse_para_scope_and_read_with_para_part_and_pagination() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_para_scope");
        let dir = _dir_guard.path();
        let doc_path = dir.join("para_read.docx");
        apply_new(
            &doc_path,
            "blank",
            "a4",
            Some("ParaRead"),
            Some("Tester"),
            false,
        )
        .unwrap();

        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
                r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
                r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
                r#"<w:p w14:paraId="11111111"><w:r><w:t>Alpha</w:t></w:r></w:p>"#,
                r#"<w:p w14:paraId="22222222"><w:r><w:t>Beta</w:t></w:r></w:p>"#,
                r#"<w:p w14:paraId="33333333"><w:bookmarkStart w:id="1" w:name="sec_gamma"/><w:r><w:t>Gamma</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
                r#"<w:p w14:paraId="44444444"><w:r><w:t>Delta</w:t></w:r></w:p>"#,
                r#"<w:p w14:paraId="55555555"><w:r><w:t>Epsilon</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.set_part_string(
            "word/header1.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:p><w:r><w:t>HdrZero</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>HdrOne</w:t></w:r></w:p>"#,
                r#"</w:hdr>"#,
            ),
        );
        commit_package(
            &mut pkg,
            &doc_path,
            &doc_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        let disk_pkg = DocxPackage::open(&doc_path).unwrap();
        let doc_xml = disk_pkg.read_part_string("word/document.xml").unwrap();
        let idx = DocumentIndex::parse(&doc_xml).unwrap();

        // Single, list, hyphen range, dotdot range, paraId, bookmark, deduplicated & sorted
        assert_eq!(parse_para_scope("p3", &idx).unwrap(), vec![3]);
        assert_eq!(parse_para_scope("p4,p1,p4", &idx).unwrap(), vec![1, 4]);
        assert_eq!(parse_para_scope("p1-p3", &idx).unwrap(), vec![1, 2, 3]);
        assert_eq!(parse_para_scope("p2..p4", &idx).unwrap(), vec![2, 3, 4]);
        assert_eq!(
            parse_para_scope("bm:sec_gamma,id:11111111,p3..p4,p2", &idx).unwrap(),
            vec![0, 2, 3, 4]
        );
        assert!(parse_para_scope("", &idx).is_err());
        assert!(parse_para_scope("p99", &idx).is_err());

        // Pagination (--limit / --offset / --max-chars) works over discrete --para selection
        let (page, _, _) = build_read_page(
            &disk_pkg,
            &doc_xml,
            &idx,
            ReadView::Final,
            &ReadSliceOptions {
                para: Some("p4,p0,p2"),
                ..Default::default()
            },
            Some(1),
            Some(1),
            None,
            None,
        )
        .unwrap();
        assert_eq!(page.total, 3);
        assert_eq!(page.returned, 1);
        assert!(page.has_more);
        assert_eq!(page.next_offset, Some(2));
        assert_eq!(page.items[0].index, 2);
        assert_eq!(page.items[0].text, "Gamma");

        // cmd_read_with_opts runs cleanly under both Md and Json and respects --part
        cmd_read_with_opts(
            &doc_path,
            &ReadSliceOptions {
                para: Some("p0,p2-p3"),
                ..Default::default()
            },
            None,
            ReadFormat::Md,
            ReadView::Final,
            None,
            None,
            Some(100),
        )
        .unwrap();
        cmd_read_with_opts(
            &doc_path,
            &ReadSliceOptions {
                para: Some("p1"),
                ..Default::default()
            },
            Some("header1"),
            ReadFormat::Json,
            ReadView::Final,
            None,
            None,
            None,
        )
        .unwrap();
    }

    #[test]
    fn validate_fails_on_unbound_prefixes_across_document_header_and_docprops() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_unbound_ns");
        let dir = _dir_guard.path();
        let doc_path = dir.join("unbound_ns.docx");
        apply_new(
            &doc_path,
            "blank",
            "a4",
            Some("Namespace Test"),
            Some("Tester"),
            false,
        )
        .unwrap();

        {
            let mut pkg = DocxPackage::open(&doc_path).unwrap();
            let ct = pkg.read_part_string("[Content_Types].xml").unwrap();
            pkg.set_part_string(
                "[Content_Types].xml",
                &ct.replace(
                    "</Types>",
                    r#"<Override PartName="/word/header1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"/></Types>"#,
                ),
            );
            pkg.set_part_string(
                "word/document.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                    r#"<w:p w14:paraId="11111111"><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p>"#,
                    r#"<w:sectPr/></w:body></w:document>"#,
                ),
            );
            pkg.set_part_string(
                "word/header1.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                    r#"<w:p><w:r><w:drawing><wp:docPr id="1" name="Pic"/></w:drawing></w:r></w:p>"#,
                    r#"</w:hdr>"#,
                ),
            );
            pkg.set_part_string(
                "docProps/core.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:x=""><dc:title>Test</dc:title></cp:coreProperties>"#,
                ),
            );
            pkg.save_atomic(
                &doc_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }

        let rep = build_validate_report(&doc_path).unwrap();
        assert!(!rep.ok);
        let joined = rep.part_errors.join("\n");
        assert!(
            joined.contains("word/document.xml") && joined.contains("unbound namespace prefix"),
            "{joined}"
        );
        assert!(
            joined.contains("word/header1.xml") && joined.contains("unbound namespace prefix 'wp'"),
            "{joined}"
        );
        assert!(
            joined.contains("docProps/core.xml")
                && joined.contains("illegal empty namespace declaration"),
            "{joined}"
        );
        assert!(cmd_validate(&doc_path, false).is_err());

        // Fixing namespace declarations makes validation pass cleanly.
        {
            let mut pkg = DocxPackage::open(&doc_path).unwrap();
            pkg.set_part_string(
                "word/document.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body>"#,
                    r#"<w:p w14:paraId="11111111"><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p>"#,
                    r#"<w:sectPr/></w:body></w:document>"#,
                ),
            );
            pkg.set_part_string(
                "word/header1.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing">"#,
                    r#"<w:p><w:r><w:drawing><wp:docPr id="1" name="Pic"/></w:drawing></w:r></w:p>"#,
                    r#"</w:hdr>"#,
                ),
            );
            pkg.set_part_string(
                "docProps/core.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Test</dc:title></cp:coreProperties>"#,
                ),
            );
            pkg.save_atomic(
                &doc_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }
        cmd_validate(&doc_path, false).unwrap();
    }

    #[test]
    fn validate_enforces_typed_docprops_core_and_app_fields() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_typed_docprops");
        let dir = _dir_guard.path();
        let bad_empty_path = dir.join("bad_empty_props.docx");
        apply_new(
            &bad_empty_path,
            "blank",
            "a4",
            Some("Props Test"),
            Some("Tester"),
            false,
        )
        .unwrap();

        {
            let mut pkg = DocxPackage::open(&bad_empty_path).unwrap();
            pkg.set_part_string(
                "docProps/core.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">"#,
                    r#"<dc:title>Props Test</dc:title>"#,
                    r#"<cp:lastPrinted></cp:lastPrinted>"#,
                    r#"<dcterms:created xsi:type="dcterms:W3CDTF">not-a-date</dcterms:created>"#,
                    r#"<dcterms:modified xsi:type="dcterms:W3CDTF">2026-02-30T10:00:00Z</dcterms:modified>"#,
                    r#"</cp:coreProperties>"#,
                ),
            );
            pkg.set_part_string(
                "docProps/app.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">"#,
                    r#"<Application>wordx</Application>"#,
                    r#"<Words>abc</Words>"#,
                    r#"<Paragraphs/>"#,
                    r#"<ScaleCrop>maybe</ScaleCrop>"#,
                    r#"</Properties>"#,
                ),
            );
            pkg.save_atomic(
                &bad_empty_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }

        let rep = build_validate_report(&bad_empty_path).unwrap();
        assert!(!rep.ok);
        let errs = rep.part_errors.join("\n");
        assert!(errs.contains("empty <cp:lastPrinted>"), "{errs}");
        assert!(
            errs.contains("invalid ISO-8601 xsd:dateTime 'not-a-date'"),
            "{errs}"
        );
        assert!(
            errs.contains("invalid ISO-8601 xsd:dateTime '2026-02-30T10:00:00Z'"),
            "{errs}"
        );
        assert!(errs.contains("invalid integer 'abc' in <Words>"), "{errs}");
        assert!(errs.contains("empty <Paragraphs/>"), "{errs}");
        assert!(
            errs.contains("invalid boolean 'maybe' in <ScaleCrop>"),
            "{errs}"
        );
        assert!(cmd_validate(&bad_empty_path, false).is_err());

        // Self-closing <cp:lastPrinted/> is also rejected; valid ISO-8601 + ints/bools pass.
        {
            let mut pkg = DocxPackage::open(&bad_empty_path).unwrap();
            pkg.set_part_string(
                "docProps/core.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">"#,
                    r#"<cp:lastPrinted/>"#,
                    r#"</cp:coreProperties>"#,
                ),
            );
            pkg.set_part_string(
                "docProps/app.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">"#,
                    r#"<Application>wordx</Application><Words>42</Words><Paragraphs>3</Paragraphs><ScaleCrop>false</ScaleCrop><LinksUpToDate>0</LinksUpToDate>"#,
                    r#"</Properties>"#,
                ),
            );
            pkg.save_atomic(
                &bad_empty_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }
        let self_close_rep = build_validate_report(&bad_empty_path).unwrap();
        assert!(!self_close_rep.ok);
        assert!(
            self_close_rep
                .part_errors
                .iter()
                .any(|e| e.contains("empty <cp:lastPrinted/>"))
        );

        {
            let mut pkg = DocxPackage::open(&bad_empty_path).unwrap();
            pkg.set_part_string(
                "docProps/core.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">"#,
                    r#"<dc:title>Props Test</dc:title>"#,
                    r#"<cp:lastPrinted>2024-02-29T12:30:00Z</cp:lastPrinted>"#,
                    r#"<dcterms:created xsi:type="dcterms:W3CDTF">2026-01-15T08:05:09.250+08:00</dcterms:created>"#,
                    r#"<dcterms:modified xsi:type="dcterms:W3CDTF">2026-01-15T08:05:09Z</dcterms:modified>"#,
                    r#"<cp:revision>2</cp:revision>"#,
                    r#"</cp:coreProperties>"#,
                ),
            );
            pkg.save_atomic(
                &bad_empty_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }
        cmd_validate(&bad_empty_path, false).unwrap();
    }

    #[test]
    fn dry_run_validates_if_match_before_skipping_write_and_new_exposes_sha256() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_dry_if_match");
        let dir = _dir_guard.path();
        let doc_path = dir.join("if_match.docx");
        let new_rep = apply_new(&doc_path, "blank", "a4", Some("Hash Test"), None, false).unwrap();
        let actual_sha = sha256_file_hex(&doc_path).unwrap();
        assert_eq!(new_rep.sha256_before, None);
        assert_eq!(new_rep.sha256_after, actual_sha);

        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        let stale_err = commit_package(
            &mut pkg,
            &doc_path,
            &doc_path,
            false,
            CommitOptions {
                dry_run: true,
                expected_sha256: Some("0".repeat(64)),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            stale_err.contains("concurrent modification detected"),
            "{stale_err}"
        );

        let ok_res = commit_package(
            &mut pkg,
            &doc_path,
            &doc_path,
            false,
            CommitOptions {
                dry_run: true,
                expected_sha256: Some(actual_sha.to_ascii_uppercase()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(ok_res.is_none());
    }

    #[test]
    fn extract_locate_needle_skips_omml_and_fields_and_batch_locates_once() {
        use std::cell::Cell;
        use wordx_bridge::{BridgeError, FieldSyncBridgeReport, PageLine, WordBridge};

        let p_mixed = concat!(
            r#"<w:p>"#,
            r#"<w:r><w:t>Eq. </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText> SEQ Equation \* ARABIC </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>1</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<m:oMath><m:r><m:t>Q+X</m:t></m:r></m:oMath>"#,
            r#"<w:r><w:t> represents diabatic heating across the tropical troposphere.</w:t></w:r>"#,
            r#"</w:p>"#,
        );
        let needle = extract_locate_needle(p_mixed).unwrap();
        assert!(!needle.contains('$'), "{needle}");
        assert!(!needle.contains("Q+X"), "{needle}");
        assert!(
            needle.starts_with("represents diabatic heating"),
            "expected longest clean literal prose span, got: {needle}"
        );

        let p_only_math = r#"<w:p><m:oMathPara><m:oMath><m:r><m:t>E=mc^2</m:t></m:r></m:oMath></m:oMathPara></w:p>"#;
        assert!(extract_locate_needle(p_only_math).is_none());

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_batch_locate");
        let dir = _dir_guard.path();
        let doc_path = dir.join("locate.docx");
        apply_new(&doc_path, "blank", "a4", Some("Locate Test"), None, false).unwrap();
        {
            let mut pkg = DocxPackage::open(&doc_path).unwrap();
            pkg.set_part_string(
                "word/document.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                    r#"<w:p><w:r><w:t>First literal paragraph</w:t></w:r></w:p>"#,
                    r#"<w:p><m:oMath><m:r><m:t>y=mx</m:t></m:r></m:oMath><w:r><w:t>Second clean literal suffix</w:t></w:r></w:p>"#,
                    r#"<w:sectPr/></w:body></w:document>"#,
                ),
            );
            pkg.save_atomic(
                &doc_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }

        struct MockLocateBridge {
            single_calls: Cell<usize>,
            batch_calls: Cell<usize>,
        }
        impl WordBridge for MockLocateBridge {
            fn is_live(&self) -> bool {
                true
            }
            fn save_and_close(&self, _doc_path: &Path) -> Result<bool, BridgeError> {
                Ok(false)
            }
            fn reopen(&self, _doc_path: &Path) -> Result<(), BridgeError> {
                Ok(())
            }
            fn locate_phrase(
                &self,
                _doc_path: &Path,
                phrase: &str,
            ) -> Result<Option<PageLine>, BridgeError> {
                self.single_calls.set(self.single_calls.get() + 1);
                if phrase.contains("missing") {
                    Ok(None)
                } else {
                    Ok(Some(PageLine { page: 2, line: 7 }))
                }
            }
            fn locate_phrases(
                &self,
                _doc_path: &Path,
                phrases: &[&str],
            ) -> Result<Vec<Option<PageLine>>, BridgeError> {
                self.batch_calls.set(self.batch_calls.get() + 1);
                Ok(phrases
                    .iter()
                    .enumerate()
                    .map(|(idx, p)| {
                        assert!(!p.contains('$'), "needle must not use OMML $: {p}");
                        Some(PageLine {
                            page: (idx as i32) + 1,
                            line: 10 + idx as i32,
                        })
                    })
                    .collect())
            }
            fn export_pdf(&self, _doc_path: &Path, _out_pdf: &Path) -> Result<(), BridgeError> {
                Err(BridgeError::UnsupportedPlatform)
            }
            fn sync_fields(&self, _doc_path: &Path) -> Result<FieldSyncBridgeReport, BridgeError> {
                Err(BridgeError::UnsupportedPlatform)
            }
        }

        let mock = MockLocateBridge {
            single_calls: Cell::new(0),
            batch_calls: Cell::new(0),
        };
        cmd_locate_with_scope_and_bridge(
            &doc_path,
            Some("missing needle"),
            None,
            &ScopeQuery::default(),
            true,
            Some(&mock),
        )
        .unwrap();
        assert_eq!(mock.single_calls.get(), 1);

        let multi_scope = ScopeQuery {
            paras: vec!["p0,p1".to_string()],
            ..Default::default()
        };
        cmd_locate_with_scope_and_bridge(&doc_path, None, None, &multi_scope, true, Some(&mock))
            .unwrap();
        assert_eq!(mock.batch_calls.get(), 1);
    }

    #[test]
    fn locate_needle_prefers_leading_unique_segment_and_scopes_para_queries_honestly() {
        use std::cell::RefCell;
        use wordx_bridge::{BridgeError, FieldSyncBridgeReport, PageLine, WordBridge};

        // Leading unique prose segment must win over a longer trailing segment after OMML.
        let p_long_tail = concat!(
            r#"<w:p>"#,
            r#"<w:r><w:t>Greenhouse gas forcing drives expansion</w:t></w:r>"#,
            r#"<m:oMath><m:r><m:t>Q+X</m:t></m:r></m:oMath>"#,
            r#"<w:r><w:t> and continues with a much longer secondary clause spanning across page boundaries in multi-model climate simulations.</w:t></w:r>"#,
            r#"</w:p>"#,
        );
        assert_eq!(
            extract_locate_needle(p_long_tail).as_deref(),
            Some("Greenhouse gas forcing drives expansion")
        );

        let p_cjk_long_tail = concat!(
            r#"<w:p>"#,
            r#"<w:r><w:t>热带对流层温度梯度变化</w:t></w:r>"#,
            r#"<m:oMath><m:r><m:t>x=1</m:t></m:r></m:oMath>"#,
            r#"<w:r><w:t>进一步导致了跨半球能量输送与哈德莱环流在过去四十年中的显著减弱，这一结果在多模式集合平均中高度一致。</w:t></w:r>"#,
            r#"</w:p>"#,
        );
        assert_eq!(
            extract_locate_needle(p_cjk_long_tail).as_deref(),
            Some("热带对流层温度梯度变化")
        );

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_scoped_locate");
        let dir = _dir_guard.path();
        let doc_path = dir.join("scoped_locate.docx");
        apply_new(&doc_path, "blank", "a4", Some("Scoped Locate"), None, false).unwrap();
        {
            let mut pkg = DocxPackage::open(&doc_path).unwrap();
            pkg.set_part_string(
                "word/document.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                    r#"<w:p><w:r><w:t>Introductory common phrase on page one.</w:t></w:r></w:p>"#,
                    r#"<w:p><w:r><w:t>Shared 64-character opening prefix across tropical Pacific ocean basins and initial baseline notes.</w:t></w:r></w:p>"#,
                    r#"<w:p><w:r><w:t>Later paragraph with common phrase followed by unique paragraph two context.</w:t></w:r></w:p>"#,
                    r#"<w:p><w:r><w:t>Shared 64-character opening prefix across tropical Pacific ocean basins and distinct later continuation.</w:t></w:r></w:p>"#,
                    r#"<w:p><w:r><w:t>Tail ends with common phrase</w:t></w:r></w:p>"#,
                    r#"<w:sectPr/></w:body></w:document>"#,
                ),
            );
            pkg.save_atomic(
                &doc_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }

        struct RecordingLocateBridge {
            seen_queries: RefCell<Vec<String>>,
        }
        impl WordBridge for RecordingLocateBridge {
            fn is_live(&self) -> bool {
                true
            }
            fn save_and_close(&self, _doc_path: &Path) -> Result<bool, BridgeError> {
                Ok(false)
            }
            fn reopen(&self, _doc_path: &Path) -> Result<(), BridgeError> {
                Ok(())
            }
            fn locate_phrase(
                &self,
                _doc_path: &Path,
                phrase: &str,
            ) -> Result<Option<PageLine>, BridgeError> {
                self.seen_queries.borrow_mut().push(phrase.to_string());
                Ok(Some(PageLine { page: 5, line: 3 }))
            }
            fn export_pdf(&self, _doc_path: &Path, _out_pdf: &Path) -> Result<(), BridgeError> {
                Err(BridgeError::UnsupportedPlatform)
            }
            fn sync_fields(&self, _doc_path: &Path) -> Result<FieldSyncBridgeReport, BridgeError> {
                Err(BridgeError::UnsupportedPlatform)
            }
        }

        let bridge = RecordingLocateBridge {
            seen_queries: RefCell::new(Vec::new()),
        };

        // 1. Query absent from p2 (even though present in p0) must NOT call global Word Find.
        let p2_only = ScopeQuery {
            paras: vec!["p2".to_string()],
            ..Default::default()
        };
        cmd_locate_with_scope_and_bridge(
            &doc_path,
            Some("on page one"),
            None,
            &p2_only,
            true,
            Some(&bridge),
        )
        .unwrap();
        assert!(
            bridge.seen_queries.borrow().is_empty(),
            "mismatched --para + --query must not search Word globally"
        );

        // 2. Query present in both p0 and p2 must forward-extend to unique p2 tail starting at query.
        cmd_locate_with_scope_and_bridge(
            &doc_path,
            Some("common phrase"),
            None,
            &p2_only,
            true,
            Some(&bridge),
        )
        .unwrap();
        let queries = bridge.seen_queries.borrow().clone();
        assert_eq!(queries.len(), 1);
        assert!(
            queries[0].starts_with("common phrase followed by unique"),
            "expected forward-extended unique needle, got: {}",
            queries[0]
        );

        // 3. Query at very end of p4 matching p0 with no unique trailing context must error cleanly.
        let p4_only = ScopeQuery {
            paras: vec!["p4".to_string()],
            ..Default::default()
        };
        let ambig_err = cmd_locate_with_scope_and_bridge(
            &doc_path,
            Some("common phrase"),
            None,
            &p4_only,
            true,
            Some(&bridge),
        )
        .unwrap_err();
        assert!(
            ambig_err.contains("p0") && ambig_err.contains("p4"),
            "{ambig_err}"
        );

        // 4. --para p3 without --query extends past 64-char prefix shared with p1.
        let p3_only = ScopeQuery {
            paras: vec!["p3".to_string()],
            ..Default::default()
        };
        cmd_locate_with_scope_and_bridge(&doc_path, None, None, &p3_only, true, Some(&bridge))
            .unwrap();
        let queries = bridge.seen_queries.borrow().clone();
        assert_eq!(queries.len(), 2);
        assert!(
            queries[1].contains("distinct later"),
            "expected disambiguated >64-char needle for p3, got: {}",
            queries[1]
        );
    }

    #[test]
    fn scope_read_search_lint_and_math_render_strip_delimiters() {
        // outer $ / $$ stripping
        cmd_math_render_with_mode("$E = mc^2$", None).unwrap();
        cmd_math_render_with_mode("$$W/m^2$$", None).unwrap();

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_scope_filters");
        let dir = _dir_guard.path();
        let doc_path = dir.join("scoped.docx");
        apply_new(&doc_path, "blank", "a4", Some("Scoped"), None, false).unwrap();
        {
            let mut pkg = DocxPackage::open(&doc_path).unwrap();
            pkg.set_part_string(
                "word/document.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                    r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Methods</w:t></w:r></w:p>"#,
                    r#"<w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Body signal alpha.</w:t></w:r></w:p>"#,
                    r#"<w:tbl><w:tr><w:tc><w:p><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Table signal beta.</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                    r#"<w:sectPr/></w:body></w:document>"#,
                ),
            );
            pkg.save_atomic(
                &doc_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        }
        let pkg = DocxPackage::open(&doc_path).unwrap();
        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        let idx = DocumentIndex::parse(&doc_xml).unwrap();
        let body_scope = ScopeQuery {
            section: Some("methods".into()),
            body_only: true,
            ..Default::default()
        };
        let (page, _, _) = build_read_page_with_scope(
            &pkg,
            &doc_xml,
            &idx,
            ReadView::Final,
            &ReadSliceOptions::default(),
            &body_scope,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].index, 1);

        let hits = search_docx_parts_with_scope(
            &pkg,
            Some((&doc_xml, &idx)),
            None,
            None,
            &ScopeQuery {
                tables_only: true,
                ..Default::default()
            },
            "signal",
            false,
            ReadView::Final,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].para_idx, 2);

        cmd_lint_with_scope(
            &doc_path,
            LintProfile::Academic,
            FailOn::None,
            None,
            &body_scope,
            false,
            true,
        )
        .unwrap();
    }

    #[test]
    fn numbered_eq_tabs_insert_after_read_and_replace_text_regression() {
        // 1. Unit check: render_paragraph_compact ignores <w:pPr><w:tabs><w:tab .../></w:tabs></w:pPr>
        //    and emits '\t' only for real inline <w:r><w:tab/></w:r> elements.
        let p_with_tabs_only = concat!(
            r#"<w:p xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:pPr><w:tabs><w:tab w:val="center" w:pos="4536"/><w:tab w:val="right" w:pos="9072"/></w:tabs></w:pPr>"#,
            r#"<w:r><w:t>Where x is the variable.</w:t></w:r>"#,
            r#"</w:p>"#,
        );
        for view in [ReadView::Final, ReadView::Original, ReadView::Markup] {
            assert_eq!(
                render_paragraph_compact(p_with_tabs_only, view),
                "Where x is the variable."
            );
        }
        let p_with_real_tabs = concat!(
            r#"<w:p xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">"#,
            r#"<w:pPr><w:tabs><w:tab w:val="center" w:pos="4536"/><w:tab w:val="right" w:pos="9072"/></w:tabs></w:pPr>"#,
            r#"<w:r><w:tab/></w:r><m:oMath><m:r><m:t>E=mc^2</m:t></m:r></m:oMath><w:r><w:tab></w:tab></w:r><w:r><w:t>(1)</w:t></w:r>"#,
            r#"</w:p>"#,
        );
        assert_eq!(
            render_paragraph_compact(p_with_real_tabs, ReadView::Final),
            "\t$E=mc^2$\t(1)"
        );

        // 2. End-to-end CLI regression: math insert-numbered --layout tabs -> edit insert-after -> read -> replace-text
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_eq_tabs_prose");
        let dir = _dir_guard.path();
        let doc_path = dir.join("eq_prose.docx");
        apply_new(&doc_path, "blank", "a4", Some("EqProse"), None, false).unwrap();

        let no_bak = CommitOptions {
            dry_run: false,
            session_backup: false,
            expected_sha256: None,
            ..CommitOptions::default()
        };
        crate::edit_cmds::cmd_edit_insert(
            &doc_path,
            None,
            Some("p0"),
            None,
            false,
            "Introductory sentence.",
            true,
            false,
            false,
            "Tester",
            no_bak.clone(),
            false,
        )
        .unwrap();

        crate::doc_cmds::cmd_math_insert_numbered(
            &doc_path,
            None,
            Some("p1"),
            None,
            "E = mc^2",
            None,
            Some("tabs"),
            false,
            no_bak.clone(),
            false,
        )
        .unwrap();

        // Insert prose paragraph right after the tabbed display equation (p2).
        crate::edit_cmds::cmd_edit_insert(
            &doc_path,
            None,
            Some("p2"),
            None,
            false,
            "where E denotes total energy.",
            true,
            false,
            false,
            "Tester",
            no_bak.clone(),
            false,
        )
        .unwrap();

        let pkg = DocxPackage::open(&doc_path).unwrap();
        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        let idx = DocumentIndex::parse(&doc_xml).unwrap();
        let eq_xml = idx.paragraphs[2].span.slice(&doc_xml);
        let prose_xml = idx.paragraphs[3].span.slice(&doc_xml);
        assert!(eq_xml.contains("<w:tabs>"));
        assert!(!prose_xml.contains("<w:tabs"));
        assert!(!prose_xml.contains("<w:pPr"));
        assert_eq!(
            idx.paragraphs[3].final_text,
            "where E denotes total energy."
        );

        let (page, _, _) = build_read_page_with_scope(
            &pkg,
            &doc_xml,
            &idx,
            ReadView::Final,
            &ReadSliceOptions::default(),
            &ScopeQuery::default(),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let eq_read = page.items.iter().find(|it| it.index == 2).unwrap();
        let prose_read = page.items.iter().find(|it| it.index == 3).unwrap();
        assert!(eq_read.text.starts_with('\t'), "{:?}", eq_read.text);
        assert!(eq_read.text.ends_with("\t(1)"), "{:?}", eq_read.text);
        assert_eq!(eq_read.text.matches('\t').count(), 2, "{:?}", eq_read.text);
        assert_eq!(prose_read.text, "where E denotes total energy.");
        assert!(!prose_read.text.starts_with('\t'));

        // Follow-up replace-text matches plain prose cleanly without needing --clear-tabs or '\t\t'.
        crate::edit_cmds::cmd_edit_replace(
            &doc_path,
            None,
            None,
            Some("p3"),
            None,
            "total energy",
            "relativistic energy",
            false,
            true,
            false,
            false,
            false,
            "Tester",
            no_bak,
            false,
        )
        .unwrap();

        let pkg_after = DocxPackage::open(&doc_path).unwrap();
        let doc_after = pkg_after.read_part_string("word/document.xml").unwrap();
        let idx_after = DocumentIndex::parse(&doc_after).unwrap();
        assert_eq!(
            idx_after.paragraphs[3].final_text,
            "where E denotes relativistic energy."
        );
    }

    #[test]
    fn validate_structural_invariants_case_collision_and_media_magic() {
        let _dir_guard =
            crate::config::TempDirGuard::create_unique("wordx_cmd_structural_validate");
        let dir = _dir_guard.path();

        let make_pkg = |extra_media: &[(&str, &[u8])], doc_body: &str, ct_extra: &str| {
            let empty_zip: Vec<u8> =
                b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                    .to_vec();
            let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
            pkg.set_part_string(
                "[Content_Types].xml",
                &format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/>{ct_extra}<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#
                ),
            );
            pkg.set_part_string(
                "word/_rels/document.xml.rels",
                r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#,
            );
            pkg.set_part_string(
                "word/document.xml",
                &format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">{doc_body}</w:document>"#
                ),
            );
            for (name, bytes) in extra_media {
                pkg.set_part_bytes(*name, bytes.to_vec());
            }
            pkg
        };

        // 1. Failing cases: empty <w:tc/>, <w:t> inside <w:del>, stray <w:delText>, unclosed fldChar,
        // case-colliding media names, and mismatched .png magic bytes.
        let bad_path = dir.join("bad_struct.docx");
        let bad_pkg = make_pkg(
            &[
                ("word/media/Pic.png", b"NOT_A_PNG_HEADER"),
                ("word/media/pic.png", b"\x89PNG\r\n\x1a\nOK"),
            ],
            concat!(
                r#"<w:body>"#,
                r#"<w:tbl><w:tr><w:tc><w:tcPr/></w:tc></w:tr></w:tbl>"#,
                r#"<w:p><w:del w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>bad</w:t></w:r></w:del></w:p>"#,
                r#"<w:p><w:r><w:delText>stray</w:delText></w:r></w:p>"#,
                r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r></w:p>"#,
                r#"<w:sectPr/></w:body>"#,
            ),
            r#"<Default Extension="png" ContentType="image/png"/>"#,
        );
        bad_pkg
            .save_atomic(
                &bad_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        let bad_rep = build_validate_report(&bad_path).unwrap();
        assert!(!bad_rep.ok);
        let errs = bad_rep.part_errors.join("\n");
        assert!(errs.contains("[STRUCT-TC-NO-P]"), "{errs}");
        assert!(errs.contains("[STRUCT-DELTEXT]"), "{errs}");
        assert!(errs.contains("[FLD-UNBALANCED]"), "{errs}");
        assert!(errs.contains("[PKG-CASE-COLLISION]"), "{errs}");
        assert!(errs.contains("[MEDIA-MAGIC]"), "{errs}");
        assert_eq!(bad_rep.case_colliding_zip_entries.len(), 1);

        // 2. Clean pass cases: nested table with trailing <w:p>, w:del with delText,
        // moveFrom with <w:t>, balanced field chars, mc:Fallback ignored, and valid PNG/SVG headers.
        let ok_path = dir.join("ok_struct.docx");
        let ok_pkg = make_pkg(
            &[
                ("word/media/ok.png", b"\x89PNG\r\n\x1a\nDATA"),
                (
                    "word/media/vec.svg",
                    b"  <svg xmlns=\"http://www.w3.org/2000/svg\"/>",
                ),
            ],
            concat!(
                r#"<w:body>"#,
                r#"<w:tbl><w:tr><w:tc><w:tbl><w:tr><w:tc><w:p><w:r><w:t>Inner</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p/></w:tc></w:tr></w:tbl>"#,
                r#"<w:p><w:del w:id="2" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>deleted</w:delText></w:r></w:del><w:moveFrom w:id="3" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>moved</w:t></w:r></w:moveFrom></w:p>"#,
                r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                r#"<w:p><mc:AlternateContent><mc:Choice Requires="w14"><w:r><w:t>ok</w:t></w:r></mc:Choice><mc:Fallback><w:r><w:fldChar w:fldCharType="begin"/><w:delText>ignored</w:delText></w:r></mc:Fallback></mc:AlternateContent></w:p>"#,
                r#"<w:sectPr/></w:body>"#,
            ),
            r#"<Default Extension="png" ContentType="image/png"/><Default Extension="svg" ContentType="image/svg+xml"/>"#,
        );
        ok_pkg
            .save_atomic(
                &ok_path,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        let ok_rep = build_validate_report(&ok_path).unwrap();
        assert!(ok_rep.ok, "unexpected errors: {:?}", ok_rep.part_errors);
        assert!(ok_rep.case_colliding_zip_entries.is_empty());
    }

    #[test]
    fn validate_and_lint_neutralize_terminal_controls_in_human_diagnostics() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_terminal_diag");
        let dir = _dir_guard.path();
        let doc_path = dir.join("spoof.docx");

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
        );
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#,
        );
        // Embed a Bidi RLO + missing rId inside document content.
        pkg.set_part_string(
            "word/document.xml",
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\"><w:body><w:p><w:r><w:t>Years 1990-2020 \u{202E}rtl</w:t></w:r><w:hyperlink r:id=\"rId\u{202E}Spoof\"><w:r><w:t>link</w:t></w:r></w:hyperlink></w:p><w:sectPr/></w:body></w:document>",
        );
        pkg.save_atomic(
            &doc_path,
            SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let rep = build_validate_report(&doc_path).unwrap();
        assert!(!rep.ok);
        let escaped_err = crate::output::escape_terminal_text(&rep.part_errors[0]);
        assert!(!escaped_err.contains('\u{202E}'));
        assert!(escaped_err.contains("\\u{202e}"));

        // JSON report remains strictly valid JSON.
        let json_str = serde_json::to_string(&rep).unwrap();
        let _: serde_json::Value = serde_json::from_str(&json_str).unwrap();
    }

    #[test]
    fn read_part_all_streams_all_stories_and_preserves_single_part_json() {
        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Body </w:t></w:r><w:ins w:id="1" w:author="Ed"><w:r><w:t>added</w:t></w:r></w:ins></w:p><w:sectPr/></w:body></w:document>"#,
        );
        pkg.set_part_string(
            "word/header1.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Running Header</w:t></w:r></w:p></w:hdr>"#,
        );
        pkg.set_part_string(
            "word/footer1.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Page Footer</w:t></w:r></w:p></w:ftr>"#,
        );
        pkg.set_part_string(
            "word/footnotes.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:id="1"><w:p><w:r><w:t>Foot text</w:t></w:r></w:p></w:footnote></w:footnotes>"#,
        );
        pkg.set_part_string(
            "word/endnotes.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:endnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:endnote w:id="1"><w:p><w:r><w:t>End text</w:t></w:r></w:p></w:endnote></w:endnotes>"#,
        );
        pkg.set_part_string(
            "word/comments.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:comment w:id="1" w:author="Ed"><w:p><w:r><w:t>Comment body</w:t></w:r></w:p></w:comment></w:comments>"#,
        );

        let all_page = build_read_all_parts_page(
            &pkg,
            ReadView::Markup,
            &ReadSliceOptions::default(),
            &ScopeQuery::default(),
            Some(4),
            Some(1),
            None,
            None,
        )
        .unwrap();
        assert_eq!(all_page.total, 6);
        assert_eq!(all_page.returned, 4);
        assert!(all_page.has_more);
        assert_eq!(all_page.next_offset, Some(5));
        assert_eq!(all_page.next_range, None);
        let parts: Vec<&str> = all_page
            .items
            .iter()
            .map(|i| i.part.as_deref().unwrap())
            .collect();
        assert_eq!(
            parts,
            vec![
                "word/header1.xml",
                "word/footer1.xml",
                "word/footnotes.xml",
                "word/endnotes.xml",
            ]
        );

        // Single-part read keeps part=None and omits `"part"` in serialized JSON.
        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        let idx = DocumentIndex::parse(&doc_xml).unwrap();
        let (single, _, _) = build_read_page_with_scope(
            &pkg,
            &doc_xml,
            &idx,
            ReadView::Final,
            &ReadSliceOptions::default(),
            &ScopeQuery::default(),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(single.items.len(), 1);
        assert_eq!(single.items[0].part, None);
        let val = serde_json::to_value(&single.items[0]).unwrap();
        assert!(val.get("part").is_none());
    }
}

/// Builds a unified diff preview comparing disk `input` against in-memory `modified_pkg`.
pub fn build_package_diff_preview(
    input: &Path,
    modified_pkg: &DocxPackage,
) -> Result<String, String> {
    let orig = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let label = input
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("document.docx");

    let mut sections: Vec<String> = Vec::new();
    let mut doc_para_diff_emitted = false;

    if let (Ok(old_xml), Ok(new_xml)) = (
        orig.read_part_string("word/document.xml"),
        modified_pkg.read_part_string("word/document.xml"),
    ) && old_xml != new_xml
    {
        if let (Ok(old_idx), Ok(new_idx)) = (
            DocumentIndex::parse(&old_xml),
            DocumentIndex::parse(&new_xml),
        ) {
            let format_para_lines = |xml: &str, idx: &DocumentIndex| -> Vec<String> {
                idx.paragraphs
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        format!(
                            "[p{i}] {}",
                            render_paragraph_compact(p.span.slice(xml), ReadView::Final)
                        )
                    })
                    .collect()
            };
            let old_lines = format_para_lines(&old_xml, &old_idx);
            let new_lines = format_para_lines(&new_xml, &new_idx);
            let d = unified_diff_lines(
                &old_lines,
                &new_lines,
                &format!("a/{label} (word/document.xml paragraphs)"),
                &format!("b/{label} (word/document.xml paragraphs)"),
            );
            if !d.is_empty() {
                sections.push(d);
                doc_para_diff_emitted = true;
            }
        }
        if !doc_para_diff_emitted {
            let old_tags = split_xml_lines(&old_xml);
            let new_tags = split_xml_lines(&new_xml);
            let d = unified_diff_lines(
                &old_tags,
                &new_tags,
                &format!("a/{label} (word/document.xml)"),
                &format!("b/{label} (word/document.xml)"),
            );
            if !d.is_empty() {
                sections.push(d);
            }
        }
    }

    let mut parts: BTreeSet<String> = orig.part_names().into_iter().collect();
    parts.extend(modified_pkg.part_names());
    for part in parts {
        let include = part != "word/document.xml"
            && (part.starts_with("word/header")
                || part.starts_with("word/footer")
                || part == "word/footnotes.xml"
                || part == "word/endnotes.xml"
                || part == "word/styles.xml"
                || part == "word/settings.xml"
                || part == "word/comments.xml"
                || part == "word/commentsExtended.xml"
                || part == "word/commentsIds.xml"
                || part == "word/numbering.xml"
                || part == "word/fontTable.xml"
                || part == "word/people.xml"
                || (part.starts_with("word/charts/") && part.ends_with(".xml"))
                || (part.starts_with("docProps/") && part.ends_with(".xml"))
                || part.ends_with(".rels")
                || part == "[Content_Types].xml");
        if !include {
            continue;
        }
        let old_s = orig.read_part_string(&part).unwrap_or_default();
        let new_s = modified_pkg.read_part_string(&part).unwrap_or_default();
        if old_s != new_s {
            let old_tags = split_xml_lines(&old_s);
            let new_tags = split_xml_lines(&new_s);
            let d = unified_diff_lines(
                &old_tags,
                &new_tags,
                &format!("a/{label} ({part})"),
                &format!("b/{label} ({part})"),
            );
            if !d.is_empty() {
                sections.push(d);
            }
        }
    }

    Ok(sections.join("\n"))
}

fn split_xml_lines(xml: &str) -> Vec<String> {
    if xml.is_empty() {
        return Vec::new();
    }
    xml.replace("><", ">\n<")
        .lines()
        .map(str::to_string)
        .collect()
}

fn unified_diff_lines(
    old_lines: &[String],
    new_lines: &[String],
    old_header: &str,
    new_header: &str,
) -> String {
    if old_lines == new_lines {
        return String::new();
    }
    // Bounded LCS for practical paragraph/XML counts; fallback to simple full hunk if huge.
    let n = old_lines.len();
    let m = new_lines.len();
    let mut ops: Vec<(char, usize, usize)> = Vec::new();
    if n.saturating_mul(m) <= 250_000 {
        let mut dp = vec![vec![0u32; m + 1]; n + 1];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                dp[i][j] = if old_lines[i] == new_lines[j] {
                    dp[i + 1][j + 1] + 1
                } else {
                    dp[i + 1][j].max(dp[i][j + 1])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < n && j < m {
            if old_lines[i] == new_lines[j] {
                ops.push((' ', i, j));
                i += 1;
                j += 1;
            } else if dp[i + 1][j] >= dp[i][j + 1] {
                ops.push(('-', i, j));
                i += 1;
            } else {
                ops.push(('+', i, j));
                j += 1;
            }
        }
        while i < n {
            ops.push(('-', i, j));
            i += 1;
        }
        while j < m {
            ops.push(('+', i, j));
            j += 1;
        }
    } else {
        for (idx, _) in old_lines.iter().enumerate() {
            ops.push(('-', idx, 0));
        }
        for (idx, _) in new_lines.iter().enumerate() {
            ops.push(('+', n, idx));
        }
    }

    let change_indices: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, (kind, _, _))| *kind != ' ')
        .map(|(k, _)| k)
        .collect();
    if change_indices.is_empty() {
        return String::new();
    }

    let ctx = 2usize;
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    for ci in change_indices {
        let start = ci.saturating_sub(ctx);
        let end = (ci + ctx + 1).min(ops.len());
        if let Some(last) = hunks.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
            continue;
        }
        hunks.push((start, end));
    }

    let mut out = format!("--- {old_header}\n+++ {new_header}\n");
    for (hs, he) in hunks {
        let mut old_start = None;
        let mut new_start = None;
        let mut old_count = 0usize;
        let mut new_count = 0usize;
        for &(kind, oi, ni) in &ops[hs..he] {
            if kind != '+' {
                old_start.get_or_insert(oi + 1);
                old_count += 1;
            }
            if kind != '-' {
                new_start.get_or_insert(ni + 1);
                new_count += 1;
            }
        }
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            old_start.unwrap_or(1),
            old_count,
            new_start.unwrap_or(1),
            new_count
        ));
        for &(kind, oi, ni) in &ops[hs..he] {
            match kind {
                ' ' => out.push_str(&format!(" {}\n", old_lines[oi])),
                '-' => out.push_str(&format!("-{}\n", old_lines[oi])),
                '+' => out.push_str(&format!("+{}\n", new_lines[ni])),
                _ => {}
            }
        }
    }
    out.trim_end().to_string()
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorCheck {
    pub name: String,
    pub ok: bool,
    pub status: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub version: String,
    pub os: String,
    pub arch: String,
    pub mcp_tools_count: usize,
    pub checks: Vec<DoctorCheck>,
}

fn find_binary_in_path(names: &[&str]) -> Option<String> {
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(redact_home_path(&cand.display().to_string()));
            }
        }
    }
    None
}

/// Runs `cmd` with null stdio and a strict wall-clock deadline, reaping or
/// killing the child so a probe can never hang or leak a process.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn run_bounded_status_check(mut cmd: std::process::Command, timeout: std::time::Duration) -> bool {
    let mut child = match cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return false,
    };

    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn reg_exe_path() -> PathBuf {
    if let Some(root) = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("WINDIR")) {
        let cand = PathBuf::from(root).join("System32").join("reg.exe");
        if cand.is_file() {
            return cand;
        }
    }
    PathBuf::from("reg.exe")
}

#[cfg(target_os = "windows")]
fn probe_windows_registry_key(key: &str) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut cmd = std::process::Command::new(reg_exe_path());
    cmd.args(["query", key]).creation_flags(CREATE_NO_WINDOW);
    run_bounded_status_check(cmd, std::time::Duration::from_secs(2))
}

#[cfg(target_os = "windows")]
fn probe_windows_word_com_registered() -> bool {
    const WORD_COM_KEYS: [&str; 2] = [
        r"HKLM\SOFTWARE\Classes\Word.Application",
        r"HKCR\Word.Application",
    ];
    WORD_COM_KEYS.iter().any(|k| probe_windows_registry_key(k))
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn build_windows_word_doctor_check(registered: bool) -> DoctorCheck {
    DoctorCheck {
        name: "microsoft_word".to_string(),
        ok: registered,
        status: if registered { "ok" } else { "unavailable" }.to_string(),
        detail: if registered {
            "Word.Application COM registered (Windows COM bridge available)".to_string()
        } else {
            "Word.Application COM not registered".to_string()
        },
    }
}

fn detect_microsoft_word_check() -> DoctorCheck {
    #[cfg(target_os = "macos")]
    {
        let available = Path::new("/Applications/Microsoft Word.app").exists();
        DoctorCheck {
            name: "microsoft_word".to_string(),
            ok: available,
            status: if available { "ok" } else { "unavailable" }.to_string(),
            detail: if available {
                "/Applications/Microsoft Word.app present".to_string()
            } else {
                "/Applications/Microsoft Word.app not installed".to_string()
            },
        }
    }
    #[cfg(target_os = "windows")]
    {
        build_windows_word_doctor_check(probe_windows_word_com_registered())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        DoctorCheck {
            name: "microsoft_word".to_string(),
            ok: false,
            status: "unavailable".to_string(),
            detail: "macOS AppleScript Word bridge not applicable on this OS".to_string(),
        }
    }
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn windows_libreoffice_candidate_paths_from(
    program_files: Option<&str>,
    program_files_x86: Option<&str>,
) -> Vec<PathBuf> {
    const DEFAULT_PF: &str = r"C:\Program Files";
    const DEFAULT_PF86: &str = r"C:\Program Files (x86)";

    let pf = program_files.map(str::trim).filter(|s| !s.is_empty());
    let pf86 = program_files_x86.map(str::trim).filter(|s| !s.is_empty());

    let mut roots: Vec<&str> = Vec::new();
    for candidate in [
        pf.unwrap_or(DEFAULT_PF),
        pf86.unwrap_or(DEFAULT_PF86),
        DEFAULT_PF,
        DEFAULT_PF86,
    ] {
        if !roots.iter().any(|r| r.eq_ignore_ascii_case(candidate)) {
            roots.push(candidate);
        }
    }

    roots
        .into_iter()
        .map(|root| {
            PathBuf::from(root)
                .join("LibreOffice")
                .join("program")
                .join("soffice.exe")
        })
        .collect()
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn find_first_existing_binary(candidates: &[PathBuf]) -> Option<String> {
    candidates
        .iter()
        .find(|cand| cand.is_file())
        .map(|cand| redact_home_path(&cand.display().to_string()))
}

fn find_libreoffice_soffice() -> Option<String> {
    let path_names: &[&str] = if cfg!(target_os = "windows") {
        &["soffice.exe", "libreoffice.exe", "soffice", "libreoffice"]
    } else {
        &["soffice", "libreoffice"]
    };
    find_binary_in_path(path_names).or_else(|| {
        #[cfg(target_os = "macos")]
        {
            let mac_path = Path::new("/Applications/LibreOffice.app/Contents/MacOS/soffice");
            mac_path.exists().then(|| mac_path.display().to_string())
        }
        #[cfg(target_os = "windows")]
        {
            let pf = std::env::var("ProgramFiles").ok();
            let pf86 = std::env::var("ProgramFiles(x86)").ok();
            let candidates =
                windows_libreoffice_candidate_paths_from(pf.as_deref(), pf86.as_deref());
            find_first_existing_binary(&candidates)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            None
        }
    })
}

/// Collects local environment diagnostics (`wordx doctor`) without modifying any files
/// and with bounded 100ms network timeouts.
#[cfg(test)]
pub fn run_doctor_report() -> DoctorReport {
    let config_path = crate::config::WordxConfig::config_file_path();
    run_doctor_report_with_config(config_path.as_deref(), false)
}

/// Testable implementation of `run_doctor_report` accepting an explicit `config.toml` path
/// and `--ignore-config` flag.
pub fn run_doctor_report_with_config(
    config_path: Option<&Path>,
    ignore_config: bool,
) -> DoctorReport {
    let mut checks = Vec::new();

    // 0. config.toml syntax & readability check
    let mut cfg_zotero_db_path: Option<PathBuf> = None;
    if ignore_config {
        checks.push(DoctorCheck {
            name: "config_toml".to_string(),
            ok: true,
            status: "info".to_string(),
            detail: "ignored via --ignore-config (using defaults)".to_string(),
        });
    } else if let Some(path) = config_path {
        let disp = redact_home_path(&path.display().to_string());
        match std::fs::metadata(path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => checks.push(DoctorCheck {
                name: "config_toml".to_string(),
                ok: true,
                status: "info".to_string(),
                detail: format!("not present at {disp} (using defaults)"),
            }),
            _ => match crate::config::WordxConfig::load_from_path(path) {
                Ok(cfg) => {
                    cfg_zotero_db_path = cfg.zotero_db_path;
                    checks.push(DoctorCheck {
                        name: "config_toml".to_string(),
                        ok: true,
                        status: "ok".to_string(),
                        detail: format!("valid ({disp})"),
                    });
                }
                Err(err) => checks.push(DoctorCheck {
                    name: "config_toml".to_string(),
                    ok: false,
                    status: "error".to_string(),
                    detail: redact_home_path(&err.to_string()),
                }),
            },
        }
    } else {
        checks.push(DoctorCheck {
            name: "config_toml".to_string(),
            ok: true,
            status: "info".to_string(),
            detail: "config path unavailable (using defaults)".to_string(),
        });
    }

    // 1. Zotero SQLite discovery + read-only check
    match wordx_cite::zotero_db::discover_zotero_db(None, cfg_zotero_db_path.as_deref()) {
        Ok(cand) => {
            let disp = redact_home_path(&cand.db_path.display().to_string());
            let source_disp = redact_home_path(&cand.source);
            match wordx_cite::zotero_db::ZoteroSqliteBackend::open(&cand.db_path, &cand.source) {
                Ok(_) => checks.push(DoctorCheck {
                    name: "zotero_sqlite".to_string(),
                    ok: true,
                    status: "ok".to_string(),
                    detail: format!("readable ({disp}, source={source_disp})"),
                }),
                Err(err) => {
                    let err_disp = redact_home_path(&err.to_string());
                    checks.push(DoctorCheck {
                        name: "zotero_sqlite".to_string(),
                        ok: false,
                        status: "warn".to_string(),
                        detail: format!("found at {disp} but open failed: {err_disp}"),
                    });
                }
            }
        }
        Err(_) => checks.push(DoctorCheck {
            name: "zotero_sqlite".to_string(),
            ok: false,
            status: "not_found".to_string(),
            detail: "no Zotero zotero.sqlite found in standard profile locations".to_string(),
        }),
    }

    // 2. Better BibTeX JSON-RPC endpoint reachability (strict 100ms connect timeout)
    let bbt_addr: std::net::SocketAddr = ([127, 0, 0, 1], 23119).into();
    match std::net::TcpStream::connect_timeout(&bbt_addr, std::time::Duration::from_millis(100)) {
        Ok(_) => checks.push(DoctorCheck {
            name: "better_bibtex_rpc".to_string(),
            ok: true,
            status: "ok".to_string(),
            detail: format!("reachable at {}", wordx_cite::DEFAULT_BBT_ENDPOINT),
        }),
        Err(err) => checks.push(DoctorCheck {
            name: "better_bibtex_rpc".to_string(),
            ok: false,
            status: "offline".to_string(),
            detail: format!(
                "{} unreachable within 100ms ({err})",
                wordx_cite::DEFAULT_BBT_ENDPOINT
            ),
        }),
    }

    // 3. Microsoft Word / LibreOffice availability
    checks.push(detect_microsoft_word_check());

    let soffice_loc = find_libreoffice_soffice();
    checks.push(DoctorCheck {
        name: "libreoffice_soffice".to_string(),
        ok: soffice_loc.is_some(),
        status: if soffice_loc.is_some() {
            "ok"
        } else {
            "unavailable"
        }
        .to_string(),
        detail: soffice_loc.unwrap_or_else(|| "soffice/libreoffice binary not found".to_string()),
    });

    // 4. Temp directory writability + RAM disk / CARGO_TARGET_DIR status
    static DOCTOR_PROBE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let tmp = std::env::temp_dir();
    let probe_seq = DOCTOR_PROBE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let probe = tmp.join(format!(
        ".wordx_doctor_probe_{}_{probe_seq}",
        std::process::id()
    ));
    let tmp_ok = std::fs::write(&probe, "ok").is_ok();
    let _ = std::fs::remove_file(&probe);
    checks.push(DoctorCheck {
        name: "temp_dir".to_string(),
        ok: tmp_ok,
        status: if tmp_ok { "ok" } else { "error" }.to_string(),
        detail: format!(
            "{} ({})",
            redact_home_path(&tmp.display().to_string()),
            if tmp_ok { "writable" } else { "not writable" }
        ),
    });

    let target_dir_env = std::env::var_os("CARGO_TARGET_DIR")
        .map(|v| redact_home_path(&v.to_string_lossy()))
        .unwrap_or_else(|| "unset".to_string());
    let tmpdir_env = std::env::var_os("TMPDIR")
        .map(|v| redact_home_path(&v.to_string_lossy()))
        .unwrap_or_else(|| "unset".to_string());
    checks.push(DoctorCheck {
        name: "ramdisk_env".to_string(),
        ok: true,
        status: "info".to_string(),
        detail: format!("CARGO_TARGET_DIR={target_dir_env}, TMPDIR={tmpdir_env}"),
    });

    DoctorReport {
        version: env!("CARGO_PKG_VERSION").to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        mcp_tools_count: crate::mcp::tool_definitions().len(),
        checks,
    }
}

pub fn cmd_doctor(json_out: bool, ignore_config: bool) -> Result<(), String> {
    let config_path = crate::config::WordxConfig::config_file_path();
    let rep = run_doctor_report_with_config(config_path.as_deref(), ignore_config);
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "wordx {} ({}/{}) | MCP tools={}",
            rep.version, rep.os, rep.arch, rep.mcp_tools_count
        );
        for c in &rep.checks {
            println!(
                "  [{:<11}] {:<20} {}",
                c.status,
                c.name,
                crate::output::escape_terminal_multiline(&c.detail)
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod lint_scan_tests {
    use super::*;

    #[test]
    fn doctor_checks_config_toml_health_and_respects_custom_zotero_db_path() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_doctor_config");
        let dir = _dir_guard.path();

        // 1. Broken TOML reports config_toml as error and still completes remaining checks
        let bad_cfg = dir.join("broken_config.toml");
        std::fs::write(&bad_cfg, "author = [unclosed\n").unwrap();
        let bad_rep = run_doctor_report_with_config(Some(&bad_cfg), false);
        assert_eq!(bad_rep.checks[0].name, "config_toml");
        assert!(!bad_rep.checks[0].ok);
        assert_eq!(bad_rep.checks[0].status, "error");
        assert!(bad_rep.checks[0].detail.contains("broken_config.toml"));
        assert!(bad_rep.checks.iter().any(|c| c.name == "zotero_sqlite"));
        assert!(bad_rep.checks.iter().any(|c| c.name == "temp_dir" && c.ok));

        // 2. Valid config.toml with custom zotero_db_path reports both config_toml and zotero_sqlite as ok
        let zotero_db = dir.join("zotero.sqlite");
        {
            let conn = rusqlite::Connection::open_with_flags(
                &zotero_db,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                    | rusqlite::OpenFlags::SQLITE_OPEN_CREATE,
            )
            .unwrap();
            conn.execute_batch(
                "CREATE TABLE items (itemID INTEGER PRIMARY KEY, itemTypeID INT, key TEXT, libraryID INT, dateModified TEXT);",
            )
            .unwrap();
        }
        let good_cfg = dir.join("good_config.toml");
        let escaped_db = zotero_db.display().to_string().replace('\\', "\\\\");
        std::fs::write(
            &good_cfg,
            format!("author = \"Dr. Lin\"\nzotero_db_path = \"{escaped_db}\"\n"),
        )
        .unwrap();
        let good_rep = run_doctor_report_with_config(Some(&good_cfg), false);
        assert_eq!(good_rep.checks[0].name, "config_toml");
        assert!(good_rep.checks[0].ok);
        assert_eq!(good_rep.checks[0].status, "ok");
        let zotero_chk = good_rep
            .checks
            .iter()
            .find(|c| c.name == "zotero_sqlite")
            .unwrap();
        assert!(zotero_chk.ok, "zotero check: {zotero_chk:?}");
        assert_eq!(zotero_chk.status, "ok");

        // 3. Missing config.toml reports info and ok=true
        let missing_cfg = dir.join("missing_config.toml");
        let missing_rep = run_doctor_report_with_config(Some(&missing_cfg), false);
        assert_eq!(missing_rep.checks[0].name, "config_toml");
        assert!(missing_rep.checks[0].ok);
        assert_eq!(missing_rep.checks[0].status, "info");
    }

    fn build_sample_lint_package() -> DocxPackage {
        let empty_zip = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0".to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).expect("open empty zip");
        let doc_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>1. Introduction</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Calibri"/></w:rPr><w:t>Body text with citation</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgNumType w:start="1"/></w:sectPr></w:pPr><w:r><w:t>Section one end.</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgNumType w:start="1"/><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr>"#,
            r#"</w:body></w:document>"#,
        );
        let styles_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="Normal" w:default="1"><w:name w:val="Normal"/><w:rPr><w:rFonts w:ascii="Times New Roman"/></w:rPr></w:style>"#,
            r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:keepNext/><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
            r#"</w:styles>"#,
        );
        let settings_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:updateFields w:val="true"/></w:settings>"#,
        );
        let font_table_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:font w:name="Times New Roman"/></w:fonts>"#,
        );
        pkg.set_part_string("word/document.xml", doc_xml);
        pkg.set_part_string("word/styles.xml", styles_xml);
        pkg.set_part_string("word/settings.xml", settings_xml);
        pkg.set_part_string("word/fontTable.xml", font_table_xml);
        let (bytes, _, _) = pkg.save_to_bytes().expect("serialize sample docx");
        DocxPackage::from_bytes(bytes).expect("reopen sample docx")
    }

    #[test]
    fn build_lint_issues_and_scoped_cli_stay_within_single_scan_budget() {
        let pkg = build_sample_lint_package();

        for profile in [
            LintProfile::General,
            LintProfile::Academic,
            LintProfile::Nature,
            LintProfile::Submission,
        ] {
            reset_counted_io();
            wordx_review::lint::reset_lint_scan_counters();

            let issues =
                build_lint_issues(&pkg, profile).expect("build_lint_issues should succeed");
            assert!(
                !issues.is_empty(),
                "expected sample fixture to produce findings for {profile:?}"
            );

            let (_opens, doc_index_parses) = counted_io_counts();
            let scan_counts = wordx_review::lint::lint_scan_counters();
            let total_doc_xml_parses = doc_index_parses + scan_counts.doc_xml_scans;

            assert_eq!(
                doc_index_parses, 1,
                "profile={profile:?} expected 1 DocumentIndex::parse, got {doc_index_parses}"
            );
            assert_eq!(
                scan_counts.doc_xml_scans, 1,
                "profile={profile:?} expected 1 LintXmlScan, got {scan_counts:?}"
            );
            assert!(
                total_doc_xml_parses <= 2,
                "profile={profile:?} expected <= 2 total word/document.xml parses, got {total_doc_xml_parses}"
            );
            assert!(
                scan_counts.styles_xml_scans <= 1,
                "profile={profile:?} expected <= 1 word/styles.xml parse, got {scan_counts:?}"
            );
            assert_eq!(
                scan_counts.inline_para_ppr_scans, 0,
                "profile={profile:?} expected 0 per-paragraph <w:pPr> re-parses, got {scan_counts:?}"
            );
        }

        // Verify cmd_lint_with_scope reuses doc_xml, styles_xml, and DocumentIndex without extra parses.
        let tmp_path = std::env::temp_dir().join(format!(
            "wordx_lint_scan_budget_{}.docx",
            std::process::id()
        ));
        let (bytes, _, _) = pkg.save_to_bytes().expect("serialize temp docx");
        std::fs::write(&tmp_path, bytes).expect("write temp docx");

        reset_counted_io();
        wordx_review::lint::reset_lint_scan_counters();
        cmd_lint_with_scope(
            &tmp_path,
            LintProfile::Academic,
            FailOn::None,
            Some("0-1"),
            &ScopeQuery::default(),
            false,
            false,
        )
        .expect("cmd_lint_with_scope should succeed");
        let _ = std::fs::remove_file(&tmp_path);

        let (_opens, doc_index_parses) = counted_io_counts();
        let scan_counts = wordx_review::lint::lint_scan_counters();
        assert_eq!(
            doc_index_parses, 1,
            "scoped lint must not re-parse DocumentIndex"
        );
        assert_eq!(
            scan_counts.doc_xml_scans, 1,
            "scoped lint must scan doc_xml once"
        );
        assert_eq!(
            scan_counts.styles_xml_scans, 1,
            "scoped lint must parse styles_xml once"
        );
        assert_eq!(
            scan_counts.inline_para_ppr_scans, 0,
            "scoped lint must not re-parse per-paragraph <w:pPr>"
        );
    }

    #[test]
    fn new_from_dotx_and_md_clear_body_preserve_body_metadata_and_macro_guard() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_dotx_md_compose");
        let dir = _dir_guard.path();
        let dotx_path = dir.join("corporate.dotx");
        let dotm_path = dir.join("corporate.dotm");
        let vba_dotx = dir.join("corporate_vba.dotx");
        let md_path = dir.join("report.md");
        let out_clear = dir.join("out_clear.docx");
        let out_keep = dir.join("out_keep.docx");
        let out_cli = dir.join("out_cli.docx");
        let out_blocked = dir.join("out_blocked.docx");

        let base_bytes = wordx_pkg::build_scaffold_bytes(&NewDocOptions {
            preset: NewDocPreset::Blank,
            paper: PaperPreset::Letter,
            title: Some("Template Default Title".to_string()),
            author: Some("Template Default Author".to_string()),
            force: true,
        })
        .unwrap();
        let mut tpl = DocxPackage::from_bytes(base_bytes).unwrap();
        let ct = tpl
            .read_part_string("[Content_Types].xml")
            .unwrap()
            .replace(
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.template.main+xml",
            );
        tpl.set_part_string("[Content_Types].xml", &ct);
        tpl.set_part_string(
            "word/header1.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Corporate Header</w:t></w:r></w:p></w:hdr>"#,
        );
        tpl.set_part_string(
            "word/footer1.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Corporate Footer</w:t></w:r></w:p></w:ftr>"#,
        );
        let doc = tpl.read_part_string("word/document.xml").unwrap().replace(
            "<w:sectPr",
            "<w:p><w:r><w:t>Template Cover Page</w:t></w:r></w:p><w:sectPr",
        );
        tpl.set_part_string("word/document.xml", &doc);
        tpl.save_atomic(&dotx_path, SaveOptions::default()).unwrap();
        std::fs::copy(&dotx_path, &dotm_path).unwrap();

        tpl.set_part_bytes("word/vbaProject.bin", vec![0xD0, 0xCF, 0x11, 0xE0]);
        tpl.save_atomic(&vba_dotx, SaveOptions::default()).unwrap();

        let md = concat!(
            "---\n",
            "title: Frontmatter Title\n",
            "author: Frontmatter Author\n",
            "keywords: branded, quarterly\n",
            "---\n\n",
            "# Executive Summary\n\n",
            "Key metric $\\alpha = 1$ with a note[^1].\n\n",
            "> Quoted insight.\n\n",
            "```rust\nlet x = 42;\n```\n\n",
            "- First item\n",
            "- Second item\n\n",
            "| Metric | Value |\n",
            "| :--- | ---: |\n",
            "| Growth | 12% |\n\n",
            "[^1]: Footnote detail.\n",
        );
        std::fs::write(&md_path, md).unwrap();

        // 1. clear_body = true: replaces sample body cleanly, explicit title overrides frontmatter,
        //    omitted author falls back to frontmatter.
        let rep_clear = apply_new_from_dotx_and_md(
            &out_clear,
            &dotx_path,
            Some(&md_path),
            None,
            true,
            Some("Explicit CLI Title"),
            None,
            false,
        )
        .unwrap();
        assert_eq!(rep_clear.preset, "dotx");
        assert_eq!(rep_clear.paper, "letter");
        assert!(rep_clear.sha256_before.is_none());
        assert!(!rep_clear.sha256_after.is_empty());
        let md_rep = rep_clear.markdown.as_ref().unwrap();
        assert!(md_rep.base.paragraphs_inserted >= 4);
        assert_eq!(md_rep.base.tables_inserted, 1);
        assert_eq!(md_rep.footnotes_inserted, 1);

        let pkg_clear = DocxPackage::open(&out_clear).unwrap();
        assert!(pkg_clear.has_part("word/header1.xml"));
        assert!(pkg_clear.has_part("word/footer1.xml"));
        let clear_doc = pkg_clear.read_part_string("word/document.xml").unwrap();
        assert!(!clear_doc.contains("Template Cover Page"));
        assert!(clear_doc.contains("Executive Summary"));
        let clear_idx = DocumentIndex::parse(&clear_doc).unwrap();
        assert_eq!(
            clear_idx.paragraphs.first().unwrap().plain_text.trim(),
            "Executive Summary"
        );
        assert!(
            !clear_idx
                .paragraphs
                .last()
                .unwrap()
                .plain_text
                .trim()
                .is_empty()
        );
        let clear_core = pkg_clear.read_part_string("docProps/core.xml").unwrap();
        assert!(clear_core.contains("<dc:title>Explicit CLI Title</dc:title>"));
        assert!(clear_core.contains("<dc:creator>Frontmatter Author</dc:creator>"));
        assert!(clear_core.contains("<cp:keywords>branded, quarterly</cp:keywords>"));
        let val_clear = build_validate_report(&out_clear).unwrap();
        assert!(val_clear.ok, "clear_body dotx+md invalid: {val_clear:?}");

        // 2. clear_body = false: preserves cover page and appends Markdown before <w:sectPr>.
        std::fs::copy(&out_clear, &out_keep).unwrap();
        let rep_keep = apply_new_from_dotx_and_md(
            &out_keep,
            &dotx_path,
            None,
            Some("# Appended Section\n\nBody text after cover.\n"),
            false,
            None,
            Some("Explicit Author"),
            true,
        )
        .unwrap();
        assert_eq!(
            rep_keep.sha256_before.as_deref(),
            Some(rep_clear.sha256_after.as_str())
        );
        assert_ne!(rep_keep.sha256_after, rep_clear.sha256_after);
        let pkg_keep = DocxPackage::open(&out_keep).unwrap();
        let keep_doc = pkg_keep.read_part_string("word/document.xml").unwrap();
        let cover_pos = keep_doc.find("Template Cover Page").unwrap();
        let appended_pos = keep_doc.find("Appended Section").unwrap();
        let sect_pos = keep_doc.find("<w:sectPr").unwrap();
        assert!(cover_pos < appended_pos && appended_pos < sect_pos);
        let keep_core = pkg_keep.read_part_string("docProps/core.xml").unwrap();
        assert!(keep_core.contains("<dc:title>Template Default Title</dc:title>"));
        assert!(keep_core.contains("<dc:creator>Explicit Author</dc:creator>"));
        let val_keep = build_validate_report(&out_keep).unwrap();
        assert!(val_keep.ok, "keep_body dotx+md invalid: {val_keep:?}");

        // 3. cmd_new_full dispatches combined --from-dotx + --from-md without mutual-exclusion error.
        cmd_new_full(
            &out_cli,
            "blank",
            Some(&dotx_path),
            Some(&md_path),
            None,
            true,
            "a4",
            None,
            None,
            false,
            false,
        )
        .unwrap();
        assert!(build_validate_report(&out_cli).unwrap().ok);

        // 4. Macro-enabled .dotm and VBA-containing .dotx still fail and write no output file.
        assert!(
            apply_new_from_dotx_and_md(
                &out_blocked,
                &dotm_path,
                Some(&md_path),
                None,
                true,
                None,
                None,
                false,
            )
            .is_err()
        );
        assert!(!out_blocked.exists());
        assert!(
            apply_new_from_dotx_and_md(
                &out_blocked,
                &vba_dotx,
                Some(&md_path),
                None,
                true,
                None,
                None,
                false,
            )
            .is_err()
        );
        assert!(!out_blocked.exists());
    }

    #[test]
    fn strip_windows_verbatim_prefix_handles_utf8_cjk_and_unc_paths() {
        let cjk_drive = Path::new(r"C:\论文.docx");
        assert!(!r"C:\论文.docx".is_char_boundary(8));
        assert_eq!(
            strip_windows_verbatim_prefix_path(cjk_drive),
            PathBuf::from(r"C:\论文.docx")
        );

        let verbatim_cjk = Path::new(r"\\?\C:\论文.docx");
        assert_eq!(
            strip_windows_verbatim_prefix_path(verbatim_cjk),
            PathBuf::from(r"C:\论文.docx")
        );

        let unc_cjk = Path::new(r"\\?\UNC\server\share\论文.docx");
        assert_eq!(
            strip_windows_verbatim_prefix_path(unc_cjk),
            PathBuf::from(r"\\server\share\论文.docx")
        );

        let unc_lower = Path::new(r"\\?\unc\server\share\论文.docx");
        assert_eq!(
            strip_windows_verbatim_prefix_path(unc_lower),
            PathBuf::from(r"\\server\share\论文.docx")
        );

        let short_cjk = Path::new("论文.docx");
        assert_eq!(
            strip_windows_verbatim_prefix_path(short_cjk),
            PathBuf::from("论文.docx")
        );
    }
}
