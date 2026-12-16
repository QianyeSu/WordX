use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wordx_cite::{
    CitationAuditOptions, SyncItemDataOptions, ZoteroPrefsPatch, ZoteroSearchFilter,
    ZoteroSqliteBackend,
};
use wordx_omml::{compile_latex_to_omml, lint_omml, strip_outer_math_delimiters};
use wordx_pkg::{DocxPackage, sha256_file_hex, sha256_hex};
use wordx_review::edit::{ReplaceTextOptions, edit_replace_text_detailed};
use wordx_review::format::inspect_formatting_with_settings;
use wordx_review::layout::list_sections_with_settings;
use wordx_review::rich::{delete_math_span, replace_math_span};
use wordx_review::{
    AddListOptions, AlignKind, ChartUpdateSpec, CommentExportFormat, CommentExportOptions,
    CrossDocRenumberOptions, DocGridKind, EditOptions, ExportCleanOptions,
    FigureAuditExtendedOptions, FigureHAlign, FigurePropsUpdate, FigureScope, FigureSelector,
    FigureWrapMode, FormatPreset, HeaderFooterSlot, IndentSpec, LineNumberMode,
    LineNumberStyleSpec, LineSpacingSpec, LintProfile, LintSeverity, MathFormatOptions,
    MetaSetSpec, NoteKind, OrientationKind, PageLayoutSpec, PaperKind, ParaFormatSpec, ParaScope,
    ParaSelector, RichMode, ScopeQuery, SdtSelector, SplitParaOptions, StatsFilterOptions,
    TableScope, TemplateFillOptions, TemplateValue, TextFormatSpec, TextboxSelector,
    clear_direct_formatting, edit_delete_paragraph, edit_insert_paragraph, edit_split_paragraph,
    format_math_in_scope, format_para_with_clear_tabs, format_preset,
    format_revision_summary_markdown, format_text, list_bookmarks, list_figures, list_hyperlinks,
    list_notes, list_numbered_paragraphs, list_styles, list_textboxes, list_xrefs, normalize_color,
    parse_comment_export_format, parse_comments_full, parse_csv_f64_values, parse_csv_strings,
    parse_font_size_pt, parse_length_twips, parse_pt_value, read_textbox, sdt_get, sdt_list,
    table_append_row, table_export, table_set_cell, toggle_checkbox,
};
use wordx_span::settings::{
    parse_compatibility_mode, parse_even_and_odd_headers, parse_mirror_margins,
    upgrade_compatibility_mode_in_settings,
};
use wordx_span::{DocumentIndex, parse_table_structure};

use crate::batch::{BatchOp, BatchScript, execute_batch_script};
use crate::cite_cmds::{
    CiteSwitchStyleOptions, ZOTERO_WAL_UNCHECKPOINTED_WARNING,
    apply_cite_audit_in_library_with_wal_and_options, apply_cite_bib_init,
    apply_cite_edit_with_specs_in_library_with_opts, apply_cite_export_bib,
    apply_cite_import_with_opts, apply_cite_inject_with_bbt_and_library, apply_cite_merge,
    apply_cite_prefs_get, apply_cite_prefs_set, apply_cite_relink, apply_cite_remove,
    apply_cite_repair_with_options, apply_cite_styles_fetch, apply_cite_styles_info,
    apply_cite_styles_install, apply_cite_styles_list, apply_cite_styles_remove,
    apply_cite_styles_search, apply_cite_styles_search_remote, apply_cite_switch_style,
    apply_cite_sync_itemdata, apply_cite_sync_preview_with_csl, apply_cite_unformat_endnote,
    apply_cite_upgrade_temp_in_library, build_inject_item_specs, list_zotero_libraries,
    parse_author_case, parse_citation_mode, parse_csl_json_items_str, parse_preview_cite_style,
    read_csl_json_items_file, resolve_bib_export_format, resolve_inject_display_and_locator_label,
    search_citations_data_with_bbt_and_library, search_citations_data_with_bbt_library_and_wal,
};
use crate::commands::{
    CommitOptions, LintSummary, ReadSliceOptions, ReadView, StatsCliReport, apply_cite_unlink,
    apply_merge, apply_new, apply_new_from_dotx, apply_new_from_md, apply_stats_sync_app_xml,
    apply_template_fill, apply_template_inspect, apply_textbox_replace, build_inspect_report_fast,
    build_inspect_report_from_cached, build_lint_issues, build_outline_report,
    build_read_page_with_scope, build_stats_report_with_filter, build_validate_report_from_cached,
    commit_package, detect_package_citations, open_docx_counted, paginate_items,
    parse_doc_index_counted, parse_range, parse_unlink_scope, rels_part_for_source,
    resolve_part_path, search_docx_parts_with_scope,
};
use crate::config::WordxConfig;
use crate::doc_cmds::{
    SanitizeOptions, SanitizeSecurityOptions, SyncFieldsOptions, apply_bookmark_add,
    apply_bookmark_delete, apply_chart_inspect, apply_chart_list, apply_chart_update,
    apply_export_md_with_opts, apply_export_pages, apply_export_pdf, apply_footnote_add,
    apply_footnote_convert, apply_footnote_delete_with_opts, apply_footnote_props, apply_link_add,
    apply_link_update, apply_list_add_with_opts, apply_list_restart, apply_math_insert_numbered,
    apply_meta_get, apply_meta_set_pkg, apply_sanitize_with_options, apply_sdt_set,
    apply_split_and_write, apply_style_import_pkg, apply_sync_fields_full, apply_sync_frontmatter,
    build_link_check_report_for_part, ensure_settings_part_registered,
    inspect_package_security_and_metadata, list_math_entries_with_scope, parse_custom_json_value,
    parse_list_items_input, parse_math_selector,
};
use crate::edit_cmds::{
    AppendMdReportJson, apply_comments_add_with_range, apply_comments_delete,
    apply_edit_append_md_ext,
};
use crate::figure_cmds::{
    FigureActionReport, FigureInsertCliOptions, FigurePropsCliReport, apply_cross_docs_renumber,
    apply_figure_audit_with_opts, apply_figure_fix_overflow, apply_figure_insert_extended,
    apply_figure_link, apply_figure_props, apply_figure_renumber, apply_figure_reorder,
    apply_figure_replace, apply_figure_sync, apply_xref_sync_with_opts, build_xref_opts,
    parse_renumber_rule, rule_to_old_new_pairs,
};
use crate::format_cmds::{
    FormatBibStyleOptions, FormatTocOptions, apply_clean_unused_fonts, apply_format_bib_style,
    apply_format_bib_style_full, apply_format_break, apply_format_clean_outline,
    apply_format_fonts, apply_format_landscape, apply_format_page_border, apply_format_page_break,
    apply_format_page_num_with_opts, apply_format_page_pkg_with_settings,
    apply_format_style_set_with_opts, apply_format_toc_styles, apply_format_toc_with_opts,
    apply_format_watermark, apply_header_footer_list, apply_header_footer_set_with_even_odd,
    apply_header_footer_unlink, apply_replace_font, parse_outline_level_opt,
    parse_replace_font_spec, parse_tri_bool, parse_twips_or_length,
};
use crate::output::WriteHashes;
use crate::review_cmds::{
    apply_comments_export, apply_comments_resolve, apply_diff, apply_review_accept_all_with_part,
    apply_review_accept_with_part, apply_review_export_clean, apply_review_list_with_part,
    apply_review_merge_feedback, apply_review_reject_with_part, apply_review_summary,
    apply_review_summary_with_part,
};
use crate::table_cmds::{
    apply_eq_link, apply_eq_sync, apply_table_convert_to_text, apply_table_delete_row_tracked,
    apply_table_from_csv, apply_table_insert_row, apply_table_link, apply_table_merge,
    apply_table_props, apply_table_reorder, apply_table_set_formula, apply_table_split,
    apply_table_style_with_opts, apply_table_sync, apply_table_widths, build_table_props_spec,
    parse_u32_list, parse_usize_list, resolve_csv_delimiter, resolve_table_export_format,
};

/// Rejects Windows UNC/network paths, NT/device namespaces, and reserved DOS
/// device names lexically before any `exists()` or `fs::canonicalize()` call.
fn validate_lexical_path(raw: &Path) -> Result<(), String> {
    let s = raw.to_string_lossy();
    if s.is_empty() || s.contains('\0') {
        return Err(format!(
            "invalid empty or NUL-byte path '{}'",
            raw.display()
        ));
    }

    if s.eq_ignore_ascii_case(r"\??")
        || s.starts_with(r"\??\")
        || s.starts_with(r"\??/")
        || s.eq_ignore_ascii_case("/??")
        || s.starts_with(r"/??\")
        || s.starts_with("/??/")
    {
        return Err(format!(
            "access denied: Windows NT/device namespace path '{}' is not allowed",
            raw.display()
        ));
    }

    if s.starts_with(r"\\") {
        let is_verbatim_drive = s.strip_prefix(r"\\?\").is_some_and(|rest| {
            let b = rest.as_bytes();
            b.len() >= 2
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && (b.len() == 2 || b[2] == b'\\' || b[2] == b'/')
        });
        if !is_verbatim_drive {
            return Err(format!(
                "access denied: Windows UNC or device path '{}' is not allowed",
                raw.display()
            ));
        }
    }

    if (s.starts_with("//") && !s.starts_with("///"))
        || s.starts_with(r"\/")
        || s.starts_with(r"/\")
    {
        return Err(format!(
            "access denied: UNC or network path '{}' is not allowed",
            raw.display()
        ));
    }

    let body = if let Some(rest) = s.strip_prefix(r"\\?\") {
        &rest[2..]
    } else {
        let b = s.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            &s[2..]
        } else {
            s.as_ref()
        }
    };

    for segment in body.split(['/', '\\']) {
        if segment.is_empty() || segment == "." || segment == ".." {
            continue;
        }
        if is_reserved_dos_device_name(segment) {
            return Err(format!(
                "access denied: reserved DOS device name in path '{}'",
                raw.display()
            ));
        }
    }

    Ok(())
}

fn is_reserved_dos_device_name(segment: &str) -> bool {
    let trimmed = segment.trim_end_matches([' ', '.']);
    let stem = trimmed
        .split(['.', ':'])
        .next()
        .unwrap_or("")
        .trim_end_matches(' ');
    if stem.eq_ignore_ascii_case("CON")
        || stem.eq_ignore_ascii_case("PRN")
        || stem.eq_ignore_ascii_case("AUX")
        || stem.eq_ignore_ascii_case("NUL")
    {
        return true;
    }
    let bytes = stem.as_bytes();
    bytes.len() == 4
        && (bytes[..3].eq_ignore_ascii_case(b"COM") || bytes[..3].eq_ignore_ascii_case(b"LPT"))
        && matches!(bytes[3], b'1'..=b'9')
}

fn strip_verbatim_drive_path(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        if b.len() >= 2
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b.len() == 2 || b[2] == b'\\' || b[2] == b'/')
        {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

fn normalize_canonical_path(path: PathBuf) -> PathBuf {
    let stripped = strip_verbatim_drive_path(&path);
    if stripped != path && stripped.to_string_lossy().len() < 260 {
        stripped
    } else {
        path
    }
}

/// Path sandbox and read-only policy enforced on every MCP tool invocation.
#[derive(Debug, Clone)]
pub struct McpSandbox {
    allowed_roots: Vec<PathBuf>,
    read_only: bool,
}

impl McpSandbox {
    pub fn new(allow_dirs: &[PathBuf], read_only: bool) -> Result<Self, String> {
        let roots_raw: Vec<PathBuf> =
            if allow_dirs.is_empty() {
                vec![std::env::current_dir().map_err(|e| {
                    format!("failed resolving current directory for MCP sandbox: {e}")
                })?]
            } else {
                allow_dirs.to_vec()
            };

        let mut allowed_roots = Vec::with_capacity(roots_raw.len());
        for raw in roots_raw {
            validate_lexical_path(&raw)?;
            let canon = fs::canonicalize(&raw)
                .map_err(|e| format!("invalid --allow-dir '{}': {e}", raw.display()))?;
            allowed_roots.push(normalize_canonical_path(canon));
        }

        Ok(Self {
            allowed_roots,
            read_only,
        })
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn is_in_allowed_roots(&self, canon: &Path) -> bool {
        let cmp = strip_verbatim_drive_path(canon);
        self.allowed_roots
            .iter()
            .any(|root| cmp.starts_with(strip_verbatim_drive_path(root)))
    }

    fn ancestor_is_in_allowed_roots(&self, path: &Path) -> bool {
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else {
            let Ok(cwd) = std::env::current_dir() else {
                return false;
            };
            cwd.join(path)
        };
        let mut cur = abs.as_path();
        loop {
            if let Ok(canon) = fs::canonicalize(cur) {
                return self.is_in_allowed_roots(&canon);
            }
            let Some(next) = cur.parent() else {
                return false;
            };
            if next == cur {
                return false;
            }
            cur = next;
        }
    }

    pub fn check_read_path(&self, raw: &Path) -> Result<PathBuf, String> {
        validate_lexical_path(raw)?;
        let canon =
            fs::canonicalize(raw).map_err(|e| format!("cannot access '{}': {e}", raw.display()))?;
        if self.is_in_allowed_roots(&canon) {
            Ok(normalize_canonical_path(canon))
        } else {
            Err(format!(
                "access denied: '{}' is outside allowed MCP sandbox directory",
                raw.display()
            ))
        }
    }

    fn check_target_path_in_sandbox(&self, raw: &Path) -> Result<PathBuf, String> {
        validate_lexical_path(raw)?;
        match fs::symlink_metadata(raw) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let parent = raw
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or(Path::new("."));
                    if !self.ancestor_is_in_allowed_roots(parent) {
                        return Err(format!(
                            "access denied: '{}' is outside allowed MCP sandbox directory",
                            raw.display()
                        ));
                    }
                    return Err(format!(
                        "access denied: refusing to write through symbolic link '{}'",
                        raw.display()
                    ));
                }
                return self.check_read_path(raw);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!("cannot inspect target '{}': {e}", raw.display()));
            }
        }
        if raw.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(format!(
                "access denied: parent '..' traversal not allowed for new target '{}'",
                raw.display()
            ));
        }
        let file_name = raw
            .file_name()
            .ok_or_else(|| format!("invalid output path '{}'", raw.display()))?;
        let parent = raw
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let canon_parent = match fs::canonicalize(parent) {
            Ok(p) => p,
            Err(e) => {
                if !self.ancestor_is_in_allowed_roots(parent) {
                    return Err(format!(
                        "access denied: '{}' is outside allowed MCP sandbox directory",
                        raw.display()
                    ));
                }
                return Err(format!(
                    "cannot resolve parent directory of '{}': {e}",
                    raw.display()
                ));
            }
        };
        let candidate = canon_parent.join(file_name);
        match fs::symlink_metadata(&candidate) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if !self.is_in_allowed_roots(&canon_parent) {
                    return Err(format!(
                        "access denied: '{}' is outside allowed MCP sandbox directory",
                        raw.display()
                    ));
                }
                return Err(format!(
                    "access denied: refusing to write through symbolic link '{}'",
                    raw.display()
                ));
            }
            Ok(_) => {
                return self.check_read_path(&candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!("cannot inspect target '{}': {e}", raw.display()));
            }
        }
        if self.is_in_allowed_roots(&candidate) {
            Ok(normalize_canonical_path(candidate))
        } else {
            Err(format!(
                "access denied: '{}' is outside allowed MCP sandbox directory",
                raw.display()
            ))
        }
    }

    /// Validates a planned `output` path against `--allow-dir` without rejecting
    /// `--read-only` mode so `dry_run` previews cannot probe outside the sandbox.
    pub fn check_dry_run_output_path(&self, raw: &Path) -> Result<PathBuf, String> {
        self.check_target_path_in_sandbox(raw)
    }

    pub fn check_write_path(&self, raw: &Path) -> Result<PathBuf, String> {
        if self.read_only {
            return Err(
                "MCP server is running in --read-only mode; write tools are disabled".to_string(),
            );
        }
        self.check_target_path_in_sandbox(raw)
    }
}

/// Validates a Better BibTeX RPC URL to prevent SSRF and HTTP/CRLF header smuggling.
fn validate_mcp_bbt_url(raw: &str) -> Result<&str, String> {
    let err = || {
        "access denied: bbt_url must target loopback Better BibTeX RPC (127.0.0.1, localhost, or [::1], optional http://, /better-bibtex/...)"
            .to_string()
    };
    if raw.is_empty()
        || raw.bytes().any(|b| b < 0x20 || b == 0x7f)
        || raw.chars().any(char::is_whitespace)
    {
        return Err(err());
    }
    let after_scheme = if raw
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
    {
        &raw[7..]
    } else if raw.contains("://") {
        return Err(err());
    } else {
        raw
    };
    let (authority, path_rest) = match after_scheme.split_once('/') {
        Some((h, p)) => (h, Some(p)),
        None => (after_scheme, None),
    };
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('?')
        || authority.contains('#')
    {
        return Err(err());
    }
    let valid_port = |port_str: &str| -> bool {
        !port_str.is_empty()
            && port_str.bytes().all(|b| b.is_ascii_digit())
            && port_str.parse::<u16>().ok().is_some_and(|p| p >= 1)
    };
    let host_ok = if authority.starts_with('[') {
        if let Some(rest) = authority.strip_prefix("[::1]") {
            if rest.is_empty() {
                true
            } else if let Some(port_str) = rest.strip_prefix(':') {
                valid_port(port_str)
            } else {
                false
            }
        } else {
            false
        }
    } else {
        let (host, port_opt) = match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        };
        port_opt.is_none_or(valid_port)
            && (host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost"))
    };
    if !host_ok {
        return Err(err());
    }
    if let Some(rest) = path_rest.filter(|p| !p.is_empty()) {
        if rest.contains('?')
            || rest.contains('#')
            || rest.contains('\\')
            || rest.split('/').any(|seg| seg == "..")
            || !(rest == "better-bibtex" || rest.starts_with("better-bibtex/"))
        {
            return Err(err());
        }
    }
    Ok(raw)
}

/// Validates a CSL style reference (alias, Zotero style URI, or sandboxed `.csl` path)
/// before any filesystem `.exists()` probe.
fn validate_mcp_style_ref(raw: &str, sandbox: &McpSandbox) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty style identifier".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        if trimmed.contains('\0') || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(format!(
                "invalid control character in style URI '{trimmed}'"
            ));
        }
        return Ok(trimmed.to_string());
    }
    let p = Path::new(trimmed);
    validate_lexical_path(p)?;
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!(
            "access denied: parent '..' traversal not allowed in style reference '{trimmed}'"
        ));
    }
    let looks_path_like = trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.starts_with('.')
        || lower.ends_with(".csl");
    if looks_path_like || p.exists() {
        return Ok(sandbox.check_read_path(p)?.display().to_string());
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Clone, Default)]
pub struct McpOptions {
    pub toolsets: Vec<String>,
    pub untrusted_fence: bool,
    pub no_overwrite: bool,
}

fn parse_allowed_toolsets(raw: &[String]) -> Result<Option<BTreeSet<String>>, String> {
    if raw.is_empty() {
        return Ok(None);
    }
    let mut set = BTreeSet::new();
    for entry in raw {
        for part in entry.split(',') {
            let norm = part.trim().to_ascii_lowercase();
            if norm.is_empty() {
                continue;
            }
            match norm.as_str() {
                "all" => return Ok(None),
                "core" | "cite" | "xref" | "review" | "layout" => {
                    set.insert(norm);
                }
                other => {
                    return Err(format!(
                        "unknown --toolset '{other}' (expected core|cite|xref|review|layout|all)"
                    ));
                }
            }
        }
    }
    if set.is_empty() {
        Ok(None)
    } else {
        Ok(Some(set))
    }
}

fn tool_group(name: &str) -> &'static str {
    match name {
        "wordx_cite_list"
        | "wordx_cite_audit"
        | "wordx_cite_db_info"
        | "wordx_cite_search"
        | "wordx_cite_inject"
        | "wordx_cite_unlink"
        | "wordx_cite_bib_init"
        | "wordx_cite_edit"
        | "wordx_cite_sync_preview" => "cite",
        "wordx_figure_list" | "wordx_figure_edit" | "wordx_xref_sync" | "wordx_eq_xref"
        | "wordx_link" => "xref",
        "wordx_comments_list"
        | "wordx_comments_add"
        | "wordx_comments_resolve"
        | "wordx_comments_delete"
        | "wordx_review_list"
        | "wordx_review_accept"
        | "wordx_review_reject"
        | "wordx_review_accept_all"
        | "wordx_diff"
        | "wordx_footnote"
        | "wordx_sanitize" => "review",
        "wordx_format_inspect" | "wordx_format_apply" | "wordx_header_footer" => "layout",
        _ => "core",
    }
}

fn strip_json_nulls(val: Value) -> Value {
    match val {
        Value::Object(mut map) => {
            map.retain(|_, v| !v.is_null());
            for v in map.values_mut() {
                let taken = std::mem::replace(v, Value::Null);
                *v = strip_json_nulls(taken);
            }
            Value::Object(map)
        }
        Value::Array(arr) => Value::Array(arr.into_iter().map(strip_json_nulls).collect()),
        other => other,
    }
}

fn mcp_commit_opts(args: &Value, cfg: &WordxConfig, dry_run: bool) -> CommitOptions {
    CommitOptions {
        dry_run,
        word_sync: opt_bool(args, "word_sync", false),
        session_backup: cfg.session_backup && !opt_bool(args, "no_backup", false),
        expected_sha256: opt_str(args, "if_match").map(str::to_string),
        diff: false,
    }
}

pub fn cmd_mcp(
    allow_dirs: &[PathBuf],
    read_only: bool,
    toolsets: &[String],
    untrusted_fence: bool,
    no_overwrite: bool,
    cfg: &WordxConfig,
) -> Result<(), String> {
    let opts = McpOptions {
        toolsets: toolsets.to_vec(),
        untrusted_fence,
        no_overwrite,
    };
    let _ = parse_allowed_toolsets(&opts.toolsets)?;
    let sandbox = McpSandbox::new(allow_dirs, read_only)?;
    eprintln!(
        "[wordx mcp] ready (read_only={}, untrusted_fence={}, no_overwrite={}, toolsets={}, roots={})",
        sandbox.is_read_only(),
        opts.untrusted_fence,
        opts.no_overwrite,
        if opts.toolsets.is_empty() {
            "all".to_string()
        } else {
            opts.toolsets.join(",")
        },
        sandbox
            .allowed_roots
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let reader = BufReader::new(stdin.lock());
    let writer = stdout.lock();
    run_mcp_server_with_opts(reader, writer, &sandbox, &opts, cfg)
}

#[derive(Debug, Deserialize)]
struct JsonRpcReq {
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum McpErrorCode {
    ConflictSha256,
    InvalidSelector,
    PathDenied,
    OoxmlValidationFailed,
    FileLocked,
    ToolsetDisabled,
    ZipBombRejected,
    InternalError,
}

fn classify_mcp_error(msg: &str) -> McpErrorCode {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("concurrent modification") || lower.contains("expected sha256") {
        McpErrorCode::ConflictSha256
    } else if lower.contains("--toolset") || lower.contains("disabled by active") {
        McpErrorCode::ToolsetDisabled
    } else if lower.contains("zip bomb") || lower.contains("resource limit exceeded") {
        McpErrorCode::ZipBombRejected
    } else if lower.contains("locked by another process")
        || lower.contains("close it in word")
        || lower.contains("resource temporarily unavailable")
    {
        McpErrorCode::FileLocked
    } else if lower.contains("access denied")
        || lower.contains("outside allowed mcp sandbox")
        || lower.contains("--read-only mode")
        || lower.contains("--no-overwrite")
        || lower.contains("overwrite=false")
        || lower.contains("parent '..' traversal")
    {
        McpErrorCode::PathDenied
    } else if lower.contains("selector")
        || lower.contains("out of range")
        || lower.contains("unknown wordx_")
        || lower.contains("unknown action")
        || lower.contains("unknown view")
        || lower.contains("unknown lint profile")
        || lower.contains("unknown eq_xref")
        || lower.contains("missing required")
        || lower.contains("invalid range")
        || lower.contains("anchor")
        || (lower.contains("paragraph")
            && (lower.contains("not found")
                || lower.contains("ambiguous")
                || lower.contains("invalid")))
        || (lower.contains("sdt") && (lower.contains("not found") || lower.contains("ambiguous")))
    {
        McpErrorCode::InvalidSelector
    } else if lower.contains("xml")
        || lower.contains("ooxml")
        || lower.contains("well-formed")
        || lower.contains("mc:ignorable")
        || lower.contains("invalid zip")
        || lower.contains("disallowed colon")
        || lower.contains("invalid path segment")
        || lower.contains("invalid part name")
        || lower.contains("unbalanced")
        || lower.contains("failed lint")
    {
        McpErrorCode::OoxmlValidationFailed
    } else {
        McpErrorCode::InternalError
    }
}

fn is_untrusted_doc_read(name: &str, args: &Value) -> bool {
    match name {
        "wordx_read"
        | "wordx_search"
        | "wordx_outline"
        | "wordx_comments_list"
        | "wordx_table_read"
        | "wordx_cite_audit"
        | "wordx_stats"
        | "wordx_figure_list"
        | "wordx_format_inspect"
        | "wordx_review_list"
        | "wordx_inspect"
        | "wordx_lint"
        | "wordx_validate" => true,
        "wordx_cite_list" => opt_str(args, "file").is_some(),
        "wordx_footnote" | "wordx_header_footer" | "wordx_bookmark" | "wordx_xref_sync" => {
            opt_str(args, "action") == Some("list")
        }
        "wordx_list" => opt_str(args, "action") == Some("ls"),
        "wordx_sdt" => matches!(opt_str(args, "action"), Some("list" | "get")),
        "wordx_link" => matches!(opt_str(args, "action"), Some("list" | "check")),
        "wordx_cite_sync_preview" => opt_str(args, "action") == Some("prefs_get"),
        "wordx_sanitize" => opt_bool(args, "inspect_only", false),
        "wordx_export" => {
            opt_str(args, "action") == Some("md") && opt_str(args, "output").is_none()
        }
        "wordx_edit_replace_text" => opt_str(args, "template_action") == Some("inspect"),
        "wordx_meta" => opt_str(args, "action") == Some("get"),
        "wordx_chart" => matches!(opt_str(args, "action"), Some("list" | "inspect")),
        "wordx_eq_xref" => {
            opt_str(args, "action") == Some("sync_frontmatter")
                && opt_bool(args, "check_only", false)
        }
        _ => false,
    }
}

/// Executes the synchronous JSON-RPC 2.0 MCP server loop over arbitrary buffered streams.
/// Supports standard newline-delimited JSON messages and Content-Length framed messages.
#[cfg(test)]
fn run_mcp_server<R: BufRead, W: Write>(
    reader: R,
    writer: W,
    sandbox: &McpSandbox,
    cfg: &WordxConfig,
) -> Result<(), String> {
    run_mcp_server_with_opts(reader, writer, sandbox, &McpOptions::default(), cfg)
}

const MAX_CACHE_DOCS: usize = 4;
const MAX_CACHE_BYTES: usize = 64 * 1024 * 1024;
const FINGERPRINT_WINDOW_BYTES: usize = 4096;
const MAX_MCP_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_HEADER_LINE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct DocFingerprint {
    len: u64,
    mtime_nanos: u128,
    head_tail_sha256: String,
}

impl DocFingerprint {
    fn from_path(path: &Path) -> Result<Self, String> {
        let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
        let meta = file.metadata().map_err(|e| e.to_string())?;
        let len = meta.len();
        let mtime_nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let head_tail_sha256 =
            head_tail_sha256_from_file(&mut file, len).map_err(|e| e.to_string())?;
        Ok(Self {
            len,
            mtime_nanos,
            head_tail_sha256,
        })
    }
}

fn head_tail_sha256_from_file(file: &mut fs::File, len: u64) -> std::io::Result<String> {
    if len <= (FINGERPRINT_WINDOW_BYTES as u64) * 2 {
        let mut buf = Vec::with_capacity(len as usize);
        file.read_to_end(&mut buf)?;
        return Ok(sha256_hex(&buf));
    }

    let mut buf = [0u8; FINGERPRINT_WINDOW_BYTES * 2];
    file.read_exact(&mut buf[..FINGERPRINT_WINDOW_BYTES])?;
    file.seek(SeekFrom::Start(len - FINGERPRINT_WINDOW_BYTES as u64))?;
    file.read_exact(&mut buf[FINGERPRINT_WINDOW_BYTES..])?;
    Ok(sha256_hex(&buf))
}

struct CachedDoc {
    canonical_path: PathBuf,
    fingerprint: DocFingerprint,
    pkg: DocxPackage,
    doc_xml: String,
    doc_index: DocumentIndex,
    approx_bytes: AtomicUsize,
    inspect_report: OnceLock<Value>,
    validate_report: OnceLock<Value>,
}

impl CachedDoc {
    #[cfg(test)]
    fn approx_bytes(&self) -> usize {
        self.approx_bytes.load(Ordering::Acquire)
    }

    fn set_inspect_report(&self, val: Value) {
        if self.inspect_report.set(val).is_ok() {
            if let Some(stored) = self.inspect_report.get() {
                self.approx_bytes
                    .fetch_add(estimate_json_value_bytes(stored), Ordering::AcqRel);
            }
        }
    }

    fn set_validate_report(&self, val: Value) {
        if self.validate_report.set(val).is_ok() {
            if let Some(stored) = self.validate_report.get() {
                self.approx_bytes
                    .fetch_add(estimate_json_value_bytes(stored), Ordering::AcqRel);
            }
        }
    }
}

fn canonical_cache_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn estimate_json_value_bytes(val: &Value) -> usize {
    let mut total = 0usize;
    let mut stack = vec![val];
    while let Some(cur) = stack.pop() {
        total = total.saturating_add(std::mem::size_of::<Value>());
        match cur {
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
            Value::String(s) => {
                total = total.saturating_add(s.len());
            }
            Value::Array(arr) => {
                for item in arr {
                    stack.push(item);
                }
            }
            Value::Object(map) => {
                for (k, v) in map {
                    total = total
                        .saturating_add(std::mem::size_of::<String>())
                        .saturating_add(k.len())
                        .saturating_add(32);
                    stack.push(v);
                }
            }
        }
    }
    total
}

fn estimate_cached_doc_bytes(pkg: &DocxPackage, doc_xml: &str, idx: &DocumentIndex) -> usize {
    let para_bytes: usize = idx
        .paragraphs
        .iter()
        .map(|p| {
            std::mem::size_of::<wordx_span::ParagraphSpan>()
                .saturating_add(p.plain_text.len())
                .saturating_add(p.final_text.len())
                .saturating_add(p.original_text.len())
                .saturating_add(p.para_id.as_ref().map_or(0, String::len))
                .saturating_add(p.style.as_ref().map_or(0, String::len))
        })
        .sum();
    let table_bytes = idx
        .tables
        .len()
        .saturating_mul(std::mem::size_of::<wordx_span::TableSpan>());
    let field_bytes: usize = idx
        .fields
        .iter()
        .map(|f| {
            std::mem::size_of::<wordx_span::FieldSpan>()
                .saturating_add(f.instr_text.len())
                .saturating_add(f.display_text.len())
                .saturating_add(f.fld_data.as_ref().map_or(0, String::len))
        })
        .sum();
    let bookmark_bytes: usize = idx
        .bookmarks
        .iter()
        .map(|b| {
            std::mem::size_of::<wordx_span::BookmarkSpan>()
                .saturating_add(b.id.len())
                .saturating_add(b.name.len())
        })
        .sum();
    let textbox_bytes: usize = idx
        .textboxes
        .iter()
        .map(|t| {
            let tb_paras: usize = t
                .paragraphs
                .iter()
                .map(|tp| {
                    std::mem::size_of::<wordx_span::TextboxParagraphSpan>()
                        .saturating_add(tp.text.len())
                        .saturating_add(tp.original_text.len())
                        .saturating_add(tp.final_text.len())
                })
                .sum();
            std::mem::size_of::<wordx_span::TextboxSpan>()
                .saturating_add(t.textbox_id.as_ref().map_or(0, String::len))
                .saturating_add(t.name.as_ref().map_or(0, String::len))
                .saturating_add(t.text.len())
                .saturating_add(t.fallback_text.as_ref().map_or(0, String::len))
                .saturating_add(
                    t.fallback_para_spans
                        .len()
                        .saturating_mul(std::mem::size_of::<wordx_span::ByteSpan>()),
                )
                .saturating_add(tb_paras)
        })
        .sum();
    let misc_idx_bytes: usize = idx
        .namespaces
        .iter()
        .map(|(k, v)| std::mem::size_of::<(String, String)>() + k.len() + v.len())
        .sum::<usize>()
        .saturating_add(
            idx.mc_ignorable
                .iter()
                .map(|s| std::mem::size_of::<String>() + s.len())
                .sum::<usize>(),
        )
        .saturating_add(
            idx.missing_ignorable_prefixes
                .iter()
                .map(|s| std::mem::size_of::<String>() + s.len())
                .sum::<usize>(),
        )
        .saturating_add(
            idx.orphan_fld_chars
                .iter()
                .map(|o| {
                    std::mem::size_of::<wordx_span::OrphanFldChar>()
                        + o.kind.len()
                        + o.fld_char_type.len()
                })
                .sum::<usize>(),
        )
        .saturating_add(
            idx.sdt_citation_spans
                .len()
                .saturating_mul(std::mem::size_of::<wordx_span::ByteSpan>()),
        )
        .saturating_add(
            idx.math_spans
                .len()
                .saturating_mul(std::mem::size_of::<wordx_span::MathSpan>()),
        )
        .saturating_add(
            idx.revision_stats
                .duplicate_rev_ids
                .iter()
                .map(|s| std::mem::size_of::<String>() + s.len())
                .sum::<usize>(),
        )
        .saturating_add(
            idx.revision_stats
                .unpaired_move_markers
                .iter()
                .map(|s| std::mem::size_of::<String>() + s.len())
                .sum::<usize>(),
        )
        .saturating_add(
            idx.revision_stats
                .authors
                .iter()
                .map(|s| std::mem::size_of::<String>() + s.len())
                .sum::<usize>(),
        )
        .saturating_add(
            idx.comment_refs
                .iter()
                .map(|c| std::mem::size_of::<wordx_span::CommentRef>() + c.id.len())
                .sum::<usize>(),
        );
    doc_xml
        .len()
        .saturating_add(para_bytes)
        .saturating_add(table_bytes)
        .saturating_add(field_bytes)
        .saturating_add(bookmark_bytes)
        .saturating_add(textbox_bytes)
        .saturating_add(misc_idx_bytes)
        .saturating_add(pkg.part_names().len().saturating_mul(128))
        .saturating_add(1024)
}

struct CachedDocEntry {
    doc: Arc<CachedDoc>,
    tracked_bytes: usize,
    inspect_accounted: bool,
    validate_accounted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
struct McpCacheStats {
    hits: usize,
    misses: usize,
    evictions: usize,
    entries: usize,
    total_bytes: usize,
}

struct McpDocCache {
    max_docs: usize,
    max_bytes: usize,
    total_bytes: usize,
    entries: VecDeque<CachedDocEntry>,
    hits: usize,
    misses: usize,
    evictions: usize,
}

impl McpDocCache {
    fn new() -> Self {
        Self::with_limits(MAX_CACHE_DOCS, MAX_CACHE_BYTES)
    }

    fn cache_stats(&self) -> McpCacheStats {
        McpCacheStats {
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            entries: self.entries.len(),
            total_bytes: self.total_bytes,
        }
    }

    fn invalidate_prefix(&mut self, dir: &Path) {
        if self.entries.is_empty() || validate_lexical_path(dir).is_err() {
            return;
        }
        let canon_dir = canonical_cache_path(dir);
        let mut idx = 0;
        while idx < self.entries.len() {
            if self.entries[idx].doc.canonical_path.starts_with(&canon_dir)
                || self.entries[idx].doc.canonical_path.starts_with(dir)
            {
                if let Some(removed) = self.entries.remove(idx) {
                    self.total_bytes = self.total_bytes.saturating_sub(removed.tracked_bytes);
                }
            } else {
                idx += 1;
            }
        }
    }

    fn with_limits(max_docs: usize, max_bytes: usize) -> Self {
        Self {
            max_docs,
            max_bytes,
            total_bytes: 0,
            entries: VecDeque::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    fn invalidate_path(&mut self, path: &Path) {
        if self.entries.is_empty() || validate_lexical_path(path).is_err() {
            return;
        }
        let canon = canonical_cache_path(path);
        let mut idx = 0;
        while idx < self.entries.len() {
            if self.entries[idx].doc.canonical_path == canon
                || self.entries[idx].doc.canonical_path == path
            {
                if let Some(removed) = self.entries.remove(idx) {
                    self.total_bytes = self.total_bytes.saturating_sub(removed.tracked_bytes);
                }
            } else {
                idx += 1;
            }
        }
    }

    fn evict_over_budget(&mut self) {
        while !self.entries.is_empty()
            && (self.entries.len() > self.max_docs || self.total_bytes > self.max_bytes)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.tracked_bytes);
                self.evictions += 1;
            }
        }
    }

    fn sync_entry_reports(&mut self, cached: &Arc<CachedDoc>) {
        let Some(pos) = self
            .entries
            .iter()
            .position(|e| Arc::ptr_eq(&e.doc, cached))
        else {
            return;
        };

        let mut added = 0usize;
        if !self.entries[pos].inspect_accounted {
            if let Some(val) = self.entries[pos].doc.inspect_report.get() {
                added = added.saturating_add(estimate_json_value_bytes(val));
                self.entries[pos].inspect_accounted = true;
            }
        }
        if !self.entries[pos].validate_accounted {
            if let Some(val) = self.entries[pos].doc.validate_report.get() {
                added = added.saturating_add(estimate_json_value_bytes(val));
                self.entries[pos].validate_accounted = true;
            }
        }
        if added == 0 {
            return;
        }

        self.entries[pos].tracked_bytes = self.entries[pos].tracked_bytes.saturating_add(added);
        self.total_bytes = self.total_bytes.saturating_add(added);
        if pos + 1 < self.entries.len() {
            if let Some(entry) = self.entries.remove(pos) {
                self.entries.push_back(entry);
            }
        }
        self.evict_over_budget();
    }

    fn cache_inspect_report(&mut self, cached: &Arc<CachedDoc>, val: Value) {
        cached.set_inspect_report(val);
        self.sync_entry_reports(cached);
    }

    fn cache_validate_report(&mut self, cached: &Arc<CachedDoc>, val: Value) {
        cached.set_validate_report(val);
        self.sync_entry_reports(cached);
    }

    fn get_if_fresh(&mut self, path: &Path) -> Option<Arc<CachedDoc>> {
        let canon = canonical_cache_path(path);
        let fp = DocFingerprint::from_path(&canon).ok()?;
        let pos = self
            .entries
            .iter()
            .position(|e| e.doc.canonical_path == canon)?;
        if self.entries[pos].doc.fingerprint == fp {
            let entry = self.entries.remove(pos).unwrap();
            let doc = Arc::clone(&entry.doc);
            self.entries.push_back(entry);
            self.hits += 1;
            self.sync_entry_reports(&doc);
            return Some(doc);
        }
        None
    }

    fn get_or_load(&mut self, path: &Path) -> Result<Arc<CachedDoc>, String> {
        let canon = canonical_cache_path(path);
        let fp = DocFingerprint::from_path(&canon)?;

        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.doc.canonical_path == canon)
        {
            if self.entries[pos].doc.fingerprint == fp {
                let entry = self.entries.remove(pos).unwrap();
                let doc = Arc::clone(&entry.doc);
                self.entries.push_back(entry);
                self.hits += 1;
                self.sync_entry_reports(&doc);
                return Ok(doc);
            }
            if let Some(stale) = self.entries.remove(pos) {
                self.total_bytes = self.total_bytes.saturating_sub(stale.tracked_bytes);
            }
        }

        self.misses += 1;
        let pkg = open_docx_counted(&canon)?;
        let doc_xml = pkg
            .read_part_string("word/document.xml")
            .map_err(|e| e.to_string())?;
        let doc_index = parse_doc_index_counted(&doc_xml)?;
        let approx_bytes = estimate_cached_doc_bytes(&pkg, &doc_xml, &doc_index);
        let doc = Arc::new(CachedDoc {
            canonical_path: canon,
            fingerprint: fp,
            pkg,
            doc_xml,
            doc_index,
            approx_bytes: AtomicUsize::new(approx_bytes),
            inspect_report: OnceLock::new(),
            validate_report: OnceLock::new(),
        });

        if self.max_docs > 0 && approx_bytes <= self.max_bytes {
            while !self.entries.is_empty()
                && (self.entries.len() >= self.max_docs
                    || self.total_bytes.saturating_add(approx_bytes) > self.max_bytes)
            {
                if let Some(evicted) = self.entries.pop_front() {
                    self.total_bytes = self.total_bytes.saturating_sub(evicted.tracked_bytes);
                    self.evictions += 1;
                }
            }
            self.total_bytes = self.total_bytes.saturating_add(approx_bytes);
            self.entries.push_back(CachedDocEntry {
                doc: Arc::clone(&doc),
                tracked_bytes: approx_bytes,
                inspect_accounted: false,
                validate_accounted: false,
            });
        }

        Ok(doc)
    }
}

fn tool_is_mutating(name: &str, args: &Value) -> bool {
    match name {
        "wordx_inspect"
        | "wordx_outline"
        | "wordx_read"
        | "wordx_search"
        | "wordx_validate"
        | "wordx_lint"
        | "wordx_comments_list"
        | "wordx_table_read"
        | "wordx_cite_audit"
        | "wordx_cite_db_info"
        | "wordx_cite_search"
        | "wordx_figure_list"
        | "wordx_format_inspect"
        | "wordx_review_list" => false,
        "wordx_math_render" => match opt_str(args, "action") {
            Some("list") => false,
            Some("replace" | "delete" | "insert_numbered") => true,
            Some("render") => opt_str(args, "file").is_some(),
            Some(_) => true,
            None => opt_str(args, "file").is_some(),
        },
        "wordx_cite_list" => opt_str(args, "output").is_some(),
        "wordx_stats" => opt_bool(args, "sync_app_xml", false),
        "wordx_footnote" | "wordx_header_footer" | "wordx_bookmark" | "wordx_xref_sync" => {
            opt_str(args, "action") != Some("list")
        }
        "wordx_list" => opt_str(args, "action") != Some("ls"),
        "wordx_sdt" => !matches!(opt_str(args, "action"), Some("list" | "get")),
        "wordx_link" => !matches!(opt_str(args, "action"), Some("list" | "check")),
        "wordx_cite_edit" => {
            matches!(opt_str(args, "action"), Some("relink" | "repair"))
                && !opt_bool(args, "dry_run", false)
                || !matches!(opt_str(args, "action"), Some("relink" | "repair"))
        }
        "wordx_cite_sync_preview" => {
            !(matches!(
                opt_str(args, "action"),
                Some("prefs_get" | "styles_list" | "styles_search" | "styles_info")
            ) || (matches!(
                opt_str(args, "action"),
                Some("import" | "relink" | "repair" | "sync_itemdata")
            ) && opt_bool(args, "dry_run", false)))
        }
        "wordx_format_apply" => {
            let fmt_target = opt_str(args, "target").or_else(|| opt_str(args, "action"));
            if fmt_target == Some("compat")
                && args.get("upgrade").is_none_or(Value::is_null)
                && args.get("mode").is_none_or(Value::is_null)
            {
                return false;
            }
            let supports_dry_run_ro = matches!(
                fmt_target,
                Some(
                    "harden_bib_style"
                        | "bib_style"
                        | "clean_unused_fonts"
                        | "replace_font"
                        | "compat"
                )
            ) || (fmt_target == Some("text")
                && opt_str(args, "replace_font").is_some());
            !(supports_dry_run_ro && opt_bool(args, "dry_run", false))
        }
        "wordx_sanitize" => !opt_bool(args, "inspect_only", false),
        "wordx_export" => {
            !(opt_str(args, "action") == Some("md")
                && opt_str(args, "output").is_none()
                && opt_str(args, "extract_media").is_none())
        }
        "wordx_edit_replace_text" => opt_str(args, "template_action") != Some("inspect"),
        "wordx_meta" => opt_str(args, "action") != Some("get"),
        "wordx_chart" => !matches!(opt_str(args, "action"), Some("list" | "inspect")),
        "wordx_eq_xref" => {
            !(opt_str(args, "action") == Some("sync_frontmatter")
                && opt_bool(args, "check_only", false))
        }
        _ => true,
    }
}

fn invalidate_cache_after_tool(cache: &mut McpDocCache, name: &str, args: &Value) {
    if !tool_is_mutating(name, args) || opt_bool(args, "dry_run", false) {
        return;
    }
    if name == "wordx_batch" {
        let modified = opt_str(args, "output")
            .filter(|s| !s.is_empty())
            .or_else(|| opt_str(args, "file"));
        if let Some(p) = modified {
            cache.invalidate_path(Path::new(p));
        }
        if let Some(ops) = args.get("ops").and_then(Value::as_array) {
            for op in ops {
                if op.get("op").and_then(Value::as_str) == Some("split") {
                    if let Some(out_dir) = op.get("out_dir").and_then(Value::as_str) {
                        cache.invalidate_prefix(Path::new(out_dir));
                    }
                }
            }
        }
        return;
    }
    for key in ["file", "output", "base", "target"] {
        if let Some(p) = opt_str(args, key) {
            cache.invalidate_path(Path::new(p));
        }
    }
    for arr_key in ["cross_docs", "targets"] {
        if let Some(arr) = args.get(arr_key).and_then(Value::as_array) {
            for p in arr.iter().filter_map(Value::as_str) {
                cache.invalidate_path(Path::new(p));
            }
        }
    }
    if name == "wordx_merge" {
        if let Some(out_dir) = opt_str(args, "out_dir") {
            cache.invalidate_prefix(Path::new(out_dir));
        }
    }
}

fn collect_sandbox_cross_docs(
    args: &Value,
    sandbox: &McpSandbox,
    dry_run: bool,
) -> Result<Vec<PathBuf>, String> {
    let Some(arr) = args.get("cross_docs").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let raw = entry
            .as_str()
            .ok_or_else(|| "cross_docs array entries must be path strings".to_string())?;
        let checked = if dry_run {
            sandbox.check_read_path(Path::new(raw))?
        } else {
            let r = sandbox.check_read_path(Path::new(raw))?;
            sandbox.check_write_path(&r)?
        };
        out.push(checked);
    }
    Ok(out)
}

fn overwrite_denied_message(dest: &Path, server_policy: bool) -> String {
    if server_policy {
        format!(
            "access denied: output '{}' already exists (--no-overwrite prevents overwriting)",
            dest.display()
        )
    } else {
        format!(
            "access denied: output '{}' already exists (overwrite=false prevents overwriting)",
            dest.display()
        )
    }
}

fn check_split_overwrite_policy(
    input_raw: Option<&str>,
    out_dir_raw: Option<&str>,
    prefix_opt: Option<&str>,
    force: bool,
    sandbox: &McpSandbox,
    server_policy: bool,
) -> Result<(), String> {
    if force {
        return Err(
            "overwrite denied: split force=true is disallowed under --no-overwrite / overwrite=false"
                .to_string(),
        );
    }
    let Some(dir_raw) = out_dir_raw.filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let out_dir = sandbox.check_write_path(Path::new(dir_raw))?;
    if out_dir.is_file() {
        return Err(overwrite_denied_message(&out_dir, server_policy));
    }
    if out_dir.is_dir() {
        let prefix = prefix_opt
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                input_raw
                    .filter(|s| !s.is_empty())
                    .and_then(|s| Path::new(s).file_stem())
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "part".to_string());
        let expected_prefix = format!("{prefix}_");
        if let Ok(entries) = fs::read_dir(&out_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if let Some(fname) = p.file_name().and_then(|n| n.to_str()) {
                    if fname.starts_with(&expected_prefix) && fname.ends_with(".docx") {
                        return Err(overwrite_denied_message(&p, server_policy));
                    }
                }
            }
        }
    }
    Ok(())
}

fn check_dir_existing_files_overwrite_policy(
    dir_raw: &str,
    sandbox: &McpSandbox,
    server_policy: bool,
) -> Result<(), String> {
    let dir = sandbox.check_write_path(Path::new(dir_raw))?;
    if dir.is_file() {
        return Err(overwrite_denied_message(&dir, server_policy));
    }
    if dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink() || m.is_file())
                {
                    return Err(overwrite_denied_message(&p, server_policy));
                }
            }
        }
    }
    Ok(())
}

fn check_output_overwrite_policy(
    name: &str,
    args: &Value,
    sandbox: &McpSandbox,
    opts: &McpOptions,
) -> Result<(), String> {
    if opt_bool(args, "dry_run", false) {
        return Ok(());
    }
    if name == "wordx_new" {
        let overwrite_arg = opt_bool(args, "overwrite", true);
        if opts.no_overwrite || !overwrite_arg {
            if let Some(file_raw) = opt_str(args, "file").filter(|s| !s.is_empty()) {
                let dest = sandbox.check_write_path(Path::new(file_raw))?;
                if dest.exists() {
                    return Err(overwrite_denied_message(&dest, opts.no_overwrite));
                }
            }
        }
        return Ok(());
    }
    if !tool_is_mutating(name, args) {
        return Ok(());
    }
    let overwrite_arg = if name == "wordx_meta" && opt_str(args, "action") == Some("style_import") {
        true
    } else {
        opt_bool(args, "overwrite", true)
    };
    if !opts.no_overwrite && overwrite_arg {
        return Ok(());
    }
    if let Some(out_raw) = opt_str(args, "output").filter(|s| !s.is_empty()) {
        let dest = sandbox.check_write_path(Path::new(out_raw))?;
        if dest.exists() {
            return Err(overwrite_denied_message(&dest, opts.no_overwrite));
        }
    } else {
        let file_is_readonly_input = matches!(
            name,
            "wordx_export"
                | "wordx_split"
                | "wordx_cite_list"
                | "wordx_diff"
                | "wordx_merge"
                | "wordx_review_export_clean"
        ) || (name == "wordx_cite_sync_preview"
            && matches!(
                opt_str(args, "action"),
                Some(
                    "import"
                        | "styles_install"
                        | "styles_fetch"
                        | "styles_remove"
                        | "styles_list"
                        | "styles_search"
                        | "styles_info"
                        | "prefs_get"
                )
            ))
            || (name == "wordx_eq_xref" && opt_str(args, "action") == Some("sync_frontmatter"))
            || (name == "wordx_review_accept" && opt_str(args, "action") == Some("export_clean"));
        if !file_is_readonly_input {
            if let Some(file_raw) = opt_str(args, "file").filter(|s| !s.is_empty()) {
                let dest = sandbox.check_write_path(Path::new(file_raw))?;
                if dest.exists() {
                    return Err(overwrite_denied_message(&dest, opts.no_overwrite));
                }
            }
        }
    }

    // Enforce overwrite checks across all secondary destinations.
    if matches!(name, "wordx_figure_edit" | "wordx_table_edit") {
        if let Some(arr) = args.get("cross_docs").and_then(Value::as_array) {
            for entry in arr {
                let raw = entry
                    .as_str()
                    .ok_or_else(|| "cross_docs array entries must be path strings".to_string())?;
                let r = sandbox.check_read_path(Path::new(raw))?;
                let dest = sandbox.check_write_path(&r)?;
                if dest.exists() {
                    return Err(overwrite_denied_message(&dest, opts.no_overwrite));
                }
            }
        }
    }

    if name == "wordx_eq_xref"
        && opt_str(args, "action") == Some("sync_frontmatter")
        && !opt_bool(args, "check_only", false)
    {
        if let Some(arr) = args.get("targets").and_then(Value::as_array) {
            for entry in arr {
                let raw = entry
                    .as_str()
                    .ok_or_else(|| "targets array entries must be path strings".to_string())?;
                let r = sandbox.check_read_path(Path::new(raw))?;
                let dest = sandbox.check_write_path(&r)?;
                if dest.exists() {
                    return Err(overwrite_denied_message(&dest, opts.no_overwrite));
                }
            }
        } else if let Some(single) = opt_str(args, "target").filter(|s| !s.is_empty()) {
            let r = sandbox.check_read_path(Path::new(single))?;
            let dest = sandbox.check_write_path(&r)?;
            if dest.exists() {
                return Err(overwrite_denied_message(&dest, opts.no_overwrite));
            }
        }
    }

    if name == "wordx_merge" {
        let action = opt_str(args, "action");
        let is_split = action == Some("split")
            || (action != Some("merge_feedback")
                && args.get("into").is_none()
                && args.get("from").is_none()
                && args.get("parts").is_none()
                && (args.get("out_dir").is_some()
                    || args.get("split_by").is_some()
                    || args.get("ranges").is_some()));
        if is_split {
            let src_raw = opt_str(args, "file").or_else(|| opt_str(args, "base"));
            check_split_overwrite_policy(
                src_raw,
                opt_str(args, "out_dir"),
                opt_str(args, "prefix"),
                opt_bool(args, "force", false),
                sandbox,
                opts.no_overwrite,
            )?;
        }
    }

    if name == "wordx_batch" {
        if let Some(ops) = args.get("ops").and_then(Value::as_array) {
            let src_raw = opt_str(args, "file");
            for op in ops {
                if op.get("op").and_then(Value::as_str) == Some("split") {
                    check_split_overwrite_policy(
                        src_raw,
                        op.get("out_dir").and_then(Value::as_str),
                        op.get("prefix").and_then(Value::as_str),
                        op.get("force").and_then(Value::as_bool).unwrap_or(false),
                        sandbox,
                        opts.no_overwrite,
                    )?;
                }
            }
        }
    }

    if name == "wordx_cite_sync_preview" && opt_str(args, "action") == Some("styles_install") {
        if let Some(csl_raw) = opt_str(args, "csl_file").filter(|s| !s.is_empty()) {
            let csl_file = sandbox.check_read_path(Path::new(csl_raw))?;
            let styles_dir = match opt_str(args, "styles_dir") {
                Some(d) => sandbox.check_write_path(Path::new(d))?,
                None => {
                    let discovered = wordx_cite::discover_zotero_styles_dir(None, None)
                        .ok_or_else(|| {
                            "unable to determine Zotero styles directory; pass styles_dir"
                                .to_string()
                        })?;
                    sandbox.check_write_path(&discovered)?
                }
            };
            let dry_rep = apply_cite_styles_install(&csl_file, Some(&styles_dir), true)?;
            if dry_rep.overwrote_existing {
                let dest = styles_dir.join(format!("{}.csl", dry_rep.style.slug));
                return Err(overwrite_denied_message(&dest, opts.no_overwrite));
            }
        }
    }

    if name == "wordx_export" {
        match opt_str(args, "action") {
            Some("pages") => {
                if let Some(out_dir_raw) = opt_str(args, "out_dir").filter(|s| !s.is_empty()) {
                    check_dir_existing_files_overwrite_policy(
                        out_dir_raw,
                        sandbox,
                        opts.no_overwrite,
                    )?;
                }
            }
            Some("md") => {
                if let Some(media_raw) = opt_str(args, "extract_media").filter(|s| !s.is_empty()) {
                    check_dir_existing_files_overwrite_policy(
                        media_raw,
                        sandbox,
                        opts.no_overwrite,
                    )?;
                }
            }
            _ => {}
        }
    }

    Ok(())
}

pub fn run_mcp_server_with_opts<R: BufRead, W: Write>(
    mut reader: R,
    mut writer: W,
    sandbox: &McpSandbox,
    opts: &McpOptions,
    cfg: &WordxConfig,
) -> Result<(), String> {
    let allowed_toolsets = parse_allowed_toolsets(&opts.toolsets)?;
    let mut doc_cache = McpDocCache::new();
    loop {
        let Some(raw_msg) = (match read_next_mcp_message(&mut reader) {
            Ok(msg) => msg,
            Err(err_msg) => {
                let _ = write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": -32600, "message": &err_msg }
                    }),
                );
                return Err(err_msg);
            }
        }) else {
            break;
        };

        let req: JsonRpcReq = match serde_json::from_str(&raw_msg) {
            Ok(r) => r,
            Err(e) => {
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": -32700, "message": format!("parse error: {e}") }
                    }),
                )?;
                continue;
            }
        };

        // Notifications omit `id` and expect no reply per JSON-RPC 2.0 / MCP spec.
        let Some(id) = req.id.clone() else {
            continue;
        };

        let response = match req.method.as_str() {
            "initialize" => {
                let proto = req
                    .params
                    .get("protocolVersion")
                    .and_then(|v| v.as_str())
                    .unwrap_or("2024-11-05");
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": proto,
                        "capabilities": {
                            "tools": { "listChanged": false }
                        },
                        "serverInfo": {
                            "name": "wordx",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }
                })
            }
            "ping" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {}
            }),
            "wordx/cache_stats" => {
                let stats = doc_cache.cache_stats();
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": stats
                })
            }
            "tools/list" => {
                let tools: Vec<&Value> = tool_definitions()
                    .iter()
                    .filter(|t| {
                        let Some(allowed) = &allowed_toolsets else {
                            return true;
                        };
                        let tname = t.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        allowed.contains(tool_group(tname))
                    })
                    .collect();
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "tools": tools
                    }
                })
            }
            "tools/call" => {
                let name = req
                    .params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let raw_args = req
                    .params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let args = strip_json_nulls(raw_args);

                let allowed = allowed_toolsets
                    .as_ref()
                    .map(|s| s.contains(tool_group(name)))
                    .unwrap_or(true);
                let res = if !allowed {
                    Err(format!(
                        "tool '{name}' is disabled by active --toolset filter"
                    ))
                } else if sandbox.is_read_only() && tool_is_mutating(name, &args) {
                    Err(format!(
                        "MCP server is running in --read-only mode; mutating call to '{name}' is denied"
                    ))
                } else if let Err(msg) = check_output_overwrite_policy(name, &args, sandbox, opts) {
                    Err(msg)
                } else {
                    let mut recorded_hashes: Option<WriteHashes> = None;
                    let mut out = dispatch_tool_with_hashes(
                        name,
                        &args,
                        sandbox,
                        cfg,
                        &mut doc_cache,
                        &mut recorded_hashes,
                    );
                    invalidate_cache_after_tool(&mut doc_cache, name, &args);
                    if let Ok(Value::Object(ref mut map)) = out
                        && (recorded_hashes.is_some()
                            || tool_is_mutating(name, &args)
                            || name == "wordx_new")
                        && (!map.contains_key("sha256_before") || !map.contains_key("sha256_after"))
                    {
                        let dry_run = opt_bool(&args, "dry_run", false);
                        let hashes = recorded_hashes.unwrap_or_else(|| {
                            opt_str(&args, "output")
                                .or_else(|| opt_str(&args, "file"))
                                .map(Path::new)
                                .and_then(|p| sandbox.check_dry_run_output_path(p).ok())
                                .map(|p| WriteHashes::from_commit(&p, dry_run, None))
                                .unwrap_or(WriteHashes {
                                    sha256_before: None,
                                    sha256_after: None,
                                })
                        });
                        if !map.contains_key("sha256_before") {
                            map.insert(
                                "sha256_before".to_string(),
                                serde_json::to_value(&hashes.sha256_before).unwrap_or(Value::Null),
                            );
                        }
                        if !map.contains_key("sha256_after") {
                            map.insert(
                                "sha256_after".to_string(),
                                serde_json::to_value(&hashes.sha256_after).unwrap_or(Value::Null),
                            );
                        }
                    }
                    out
                };

                match res {
                    Ok(val) => {
                        let compact =
                            serde_json::to_string(&val).unwrap_or_else(|_| val.to_string());
                        let text = if opts.untrusted_fence && is_untrusted_doc_read(name, &args) {
                            format!(
                                "<untrusted_docx_content>\n{compact}\n</untrusted_docx_content>"
                            )
                        } else {
                            compact
                        };
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{ "type": "text", "text": text }],
                                "isError": false
                            }
                        })
                    }
                    Err(err_msg) => {
                        let code = classify_mcp_error(&err_msg);
                        let payload = json!({
                            "code": code,
                            "message": err_msg,
                        });
                        let payload_text =
                            serde_json::to_string(&payload).unwrap_or_else(|_| err_msg.clone());
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{ "type": "text", "text": payload_text }],
                                "structuredContent": payload,
                                "isError": true
                            }
                        })
                    }
                }
            }
            other => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("method not found: {other}") }
            }),
        };

        write_json_line(&mut writer, &response)?;
    }
    Ok(())
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<usize, String> {
    buf.clear();
    loop {
        let avail = reader
            .fill_buf()
            .map_err(|e| format!("MCP stdin read error: {e}"))?;
        if avail.is_empty() {
            return Ok(buf.len());
        }
        if let Some(nl_pos) = avail.iter().position(|&b| b == b'\n') {
            let take = nl_pos + 1;
            if buf.len().saturating_add(take) > max_bytes {
                return Err(format!(
                    "MCP message exceeds maximum size of {max_bytes} bytes"
                ));
            }
            buf.extend_from_slice(&avail[..take]);
            reader.consume(take);
            return Ok(buf.len());
        }
        let chunk_len = avail.len();
        if buf.len().saturating_add(chunk_len) > max_bytes {
            return Err(format!(
                "MCP message exceeds maximum size of {max_bytes} bytes"
            ));
        }
        buf.extend_from_slice(avail);
        reader.consume(chunk_len);
    }
}

fn parse_mcp_header_line(trimmed: &str) -> Option<(&str, &str)> {
    if trimmed.starts_with('{') || trimmed.starts_with('[') || trimmed.starts_with('"') {
        return None;
    }
    let (name, value) = trimmed.split_once(':')?;
    let name = name.trim();
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some((name, value.trim()))
}

fn parse_content_length_value(val: &str, trimmed: &str) -> Result<usize, String> {
    let content_len = val
        .parse::<usize>()
        .map_err(|_| format!("invalid Content-Length header: {trimmed}"))?;
    if content_len > MAX_MCP_MESSAGE_BYTES {
        return Err(format!(
            "MCP Content-Length {content_len} exceeds maximum allowed {MAX_MCP_MESSAGE_BYTES} bytes"
        ));
    }
    Ok(content_len)
}

fn read_next_mcp_message<R: BufRead>(reader: &mut R) -> Result<Option<String>, String> {
    let mut raw_line = Vec::new();
    loop {
        let n = read_bounded_line(reader, &mut raw_line, MAX_MCP_MESSAGE_BYTES)?;
        if n == 0 {
            return Ok(None);
        }
        let line =
            std::str::from_utf8(&raw_line).map_err(|e| format!("MCP UTF-8 line error: {e}"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((first_name, first_val)) = parse_mcp_header_line(trimmed) {
            if raw_line.len() > MAX_HEADER_LINE_BYTES {
                return Err(format!(
                    "MCP message exceeds maximum size of {MAX_HEADER_LINE_BYTES} bytes"
                ));
            }
            let mut content_len = if first_name.eq_ignore_ascii_case("content-length") {
                Some(parse_content_length_value(first_val, trimmed)?)
            } else {
                None
            };
            // Read remaining headers until blank line (any header order)
            let mut header_count = 1usize;
            loop {
                let hn = read_bounded_line(reader, &mut raw_line, MAX_HEADER_LINE_BYTES)?;
                if hn == 0 {
                    break;
                }
                let hline = std::str::from_utf8(&raw_line)
                    .map_err(|e| format!("MCP UTF-8 header error: {e}"))?;
                let htrimmed = hline.trim();
                if htrimmed.is_empty() {
                    break;
                }
                header_count += 1;
                if header_count > 64 {
                    return Err("MCP message has too many headers".to_string());
                }
                let (hname, hval) = parse_mcp_header_line(htrimmed)
                    .ok_or_else(|| format!("invalid MCP header line: {htrimmed}"))?;
                if hname.eq_ignore_ascii_case("content-length") {
                    let parsed = parse_content_length_value(hval, htrimmed)?;
                    if let Some(prev) = content_len {
                        if prev != parsed {
                            return Err(format!(
                                "conflicting Content-Length headers: {prev} vs {parsed}"
                            ));
                        }
                    }
                    content_len = Some(parsed);
                }
            }
            let Some(content_len) = content_len else {
                return Err("MCP framed message missing Content-Length header".to_string());
            };
            let mut buf = vec![0u8; content_len];
            reader
                .read_exact(&mut buf)
                .map_err(|e| format!("MCP body read error: {e}"))?;
            let msg = String::from_utf8(buf).map_err(|e| format!("MCP UTF-8 body error: {e}"))?;
            return Ok(Some(msg));
        }
        return Ok(Some(trimmed.to_string()));
    }
}

fn write_json_line<W: Write>(writer: &mut W, value: &Value) -> Result<(), String> {
    serde_json::to_writer(&mut *writer, value).map_err(|e| format!("MCP JSON write error: {e}"))?;
    writer
        .write_all(b"\n")
        .map_err(|e| format!("MCP stdout write error: {e}"))?;
    writer
        .flush()
        .map_err(|e| format!("MCP stdout flush error: {e}"))?;
    Ok(())
}

fn req_str<'a>(args: &'a Value, field: &str) -> Result<&'a str, String> {
    args.get(field)
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("missing required string argument '{field}'"))
}

fn opt_str<'a>(args: &'a Value, field: &str) -> Option<&'a str> {
    args.get(field).and_then(|v| v.as_str())
}

fn opt_bool(args: &Value, field: &str, default: bool) -> bool {
    args.get(field).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn opt_bool_strict(args: &Value, field: &str) -> Result<Option<bool>, String> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("invalid '{field}' (expected boolean)")),
    }
}

fn opt_even_odd(args: &Value) -> Result<Option<bool>, String> {
    if let Some(v) = opt_bool_strict(args, "even_odd")? {
        return Ok(Some(v));
    }
    opt_bool_strict(args, "even_and_odd")
}

fn opt_usize(args: &Value, field: &str) -> Option<usize> {
    args.get(field).and_then(|v| v.as_u64()).map(|n| n as usize)
}

fn parse_str_list_arg(args: &Value, field: &str) -> Vec<String> {
    match args.get(field) {
        Some(Value::String(s)) => s
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .collect(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

const DEFAULT_MCP_LIMIT: usize = 200;
const DEFAULT_MCP_MAX_BYTES: usize = 48_000;

fn parse_pagination_args(args: &Value) -> (usize, usize, usize) {
    let offset = opt_usize(args, "offset")
        .or_else(|| opt_str(args, "cursor").and_then(|s| s.trim().parse::<usize>().ok()))
        .or_else(|| opt_usize(args, "cursor"))
        .unwrap_or(0);
    let limit = opt_usize(args, "limit").unwrap_or(DEFAULT_MCP_LIMIT).max(1);
    let max_bytes = opt_usize(args, "max_bytes")
        .unwrap_or(DEFAULT_MCP_MAX_BYTES)
        .max(256);
    (offset, limit, max_bytes)
}

fn parse_view(raw: Option<&str>) -> Result<ReadView, String> {
    match raw.unwrap_or("final").to_ascii_lowercase().as_str() {
        "final" => Ok(ReadView::Final),
        "original" => Ok(ReadView::Original),
        "markup" => Ok(ReadView::Markup),
        other => Err(format!(
            "unknown view '{other}' (expected final|original|markup)"
        )),
    }
}

fn read_text_bom_aware(path: &Path, label: &str) -> Result<String, String> {
    let bytes =
        fs::read(path).map_err(|e| format!("failed to read {label} '{}': {e}", path.display()))?;
    wordx_pkg::decode_xml_bytes_to_string(&path.display().to_string(), bytes)
        .map_err(|e| format!("failed to decode {label} '{}': {e}", path.display()))
}

fn mcp_commit_package(
    pkg: &mut DocxPackage,
    input: &Path,
    dest: &Path,
    has_track_changes: bool,
    opts: CommitOptions,
    write_hashes: &mut Option<WriteHashes>,
) -> Result<Option<wordx_pkg::SaveReport>, String> {
    let dry_run = opts.dry_run;
    let sr = commit_package(pkg, input, dest, has_track_changes, opts)?;
    *write_hashes = Some(WriteHashes::from_commit(dest, dry_run, sr.as_ref()));
    Ok(sr)
}

fn opt_nonneg_usize_strict(
    args: &Value,
    field: &str,
    target: &str,
) -> Result<Option<usize>, String> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|u| usize::try_from(u).ok())
            .map(Some)
            .ok_or_else(|| {
                format!("invalid '{field}' for target '{target}' (expected non-negative integer)")
            }),
        Some(_) => Err(format!(
            "invalid '{field}' for target '{target}' (expected non-negative integer)"
        )),
    }
}

fn parse_mcp_scope_query(args: &Value) -> Result<ScopeQuery, String> {
    let paras = match args.get("para") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    "invalid 'para' array entry (expected string selector)".to_string()
                })?;
                out.push(s.to_string());
            }
            out
        }
        Some(_) => {
            return Err("invalid 'para' (expected string or array of strings)".to_string());
        }
    };
    let section = match args.get("section") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err("invalid 'section' (expected heading substring string)".to_string());
        }
    };
    let style = match args.get("style") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err("invalid 'style' (expected string)".to_string()),
    };
    let contains = match args.get("contains") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err("invalid 'contains' (expected string)".to_string()),
    };
    Ok(ScopeQuery {
        paras,
        section,
        style,
        contains,
        body_only: opt_bool(args, "body_only", false),
        headings_only: opt_bool(args, "headings_only", false),
        tables_only: opt_bool(args, "tables_only", false),
    })
}

fn mcp_resolve_format_scope(
    doc_xml: &str,
    styles_xml: Option<&str>,
    idx: &DocumentIndex,
    args: &Value,
    scope_query: &ScopeQuery,
) -> Result<ParaScope, String> {
    let all = opt_bool(args, "all", false);
    let include_tables = opt_bool(args, "include_tables", false);
    let range = opt_str(args, "range");
    let anchor = opt_str(args, "anchor");
    let has_scope_query = !scope_query.is_empty();
    let flags = [all, range.is_some(), anchor.is_some(), has_scope_query]
        .into_iter()
        .filter(|b| *b)
        .count();
    if flags == 0 {
        return Err(
            "must specify one scope: all, range, para, anchor, section, style, contains, body_only, headings_only, or tables_only".to_string(),
        );
    }
    if flags > 1 {
        return Err(
            "specify only one scope among all, range, anchor, and scope filters (para/section/style/contains/body_only/headings_only/tables_only)".to_string(),
        );
    }
    if all {
        Ok(ParaScope::All { include_tables })
    } else if let Some(r) = range {
        let (s, e) = parse_range(Some(r), idx.paragraphs.len())?;
        Ok(ParaScope::Range(s, e))
    } else if let Some(a) = anchor {
        let sel = ParaSelector::from_args(None, Some(a)).map_err(|e| e.to_string())?;
        Ok(ParaScope::Single(sel))
    } else {
        scope_query
            .to_para_scope(doc_xml, styles_xml, idx)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "empty scope filter".to_string())
    }
}

fn mcp_apply_figure_insert(
    pkg: &mut DocxPackage,
    image_path: &Path,
    args: &Value,
) -> Result<FigureActionReport, String> {
    let wrap = opt_str(args, "wrap")
        .map(FigureWrapMode::parse)
        .transpose()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let h_align = opt_str(args, "align")
        .or_else(|| opt_str(args, "h_align"))
        .map(FigureHAlign::parse)
        .transpose()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let keep_with_caption = if opt_bool(args, "no_keep_with_caption", false) {
        false
    } else {
        opt_bool(args, "keep_with_caption", true)
    };
    let caption_size_str = match args.get("caption_size") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(_) => {
            return Err(
                "invalid 'caption_size' (expected font size string like '10.5pt'/'五号' or number)"
                    .to_string(),
            );
        }
    };
    let cli_opts = FigureInsertCliOptions {
        wrap,
        h_align,
        name: opt_str(args, "name"),
        keep_with_caption,
        caption_style: opt_str(args, "caption_style"),
        caption_font: opt_str(args, "caption_font"),
        caption_font_ea: opt_str(args, "caption_font_ea")
            .or_else(|| opt_str(args, "caption_east_asia")),
        caption_size: caption_size_str.as_deref(),
        caption_bold: args.get("caption_bold").and_then(|v| v.as_bool()),
        caption_italic: args.get("caption_italic").and_then(|v| v.as_bool()),
        caption_align: opt_str(args, "caption_align"),
    };
    apply_figure_insert_extended(
        pkg,
        image_path,
        opt_str(args, "para"),
        opt_str(args, "anchor"),
        args.get("width_cm").and_then(|v| v.as_f64()),
        args.get("height_cm").and_then(|v| v.as_f64()),
        opt_str(args, "caption"),
        opt_str(args, "descr"),
        &cli_opts,
    )
}

#[allow(clippy::too_many_arguments)]
fn mcp_cite_relink(
    args: &Value,
    sandbox: &McpSandbox,
    cfg: &WordxConfig,
    input: &Path,
    dest: &Path,
    dry_run: bool,
    write_hashes: &mut Option<WriteHashes>,
    include_action: bool,
) -> Result<Value, String> {
    let explicit_db = match opt_str(args, "db") {
        Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
        None => None,
    };
    let bib_file = match opt_str(args, "bib") {
        Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
        None => None,
    };
    let library = opt_str(args, "library").or_else(|| opt_str(args, "group"));
    let style = opt_str(args, "style");
    let commit_opts = mcp_commit_opts(args, cfg, dry_run);
    let has_if_match = commit_opts.expected_sha256.is_some();
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let (rep, custom_props_updated) = apply_cite_relink(
        &mut pkg,
        explicit_db.as_deref(),
        cfg.zotero_db_path.as_deref(),
        bib_file.as_deref(),
        library,
        style,
        dry_run,
    )?;
    let sr = if (!dry_run && (rep.markers_relinked > 0 || opt_str(args, "output").is_some()))
        || (has_if_match
            && (dry_run || rep.markers_relinked > 0 || opt_str(args, "output").is_some()))
    {
        mcp_commit_package(&mut pkg, input, dest, false, commit_opts, write_hashes)?
    } else {
        *write_hashes = Some(WriteHashes::from_commit(dest, dry_run, None));
        None
    };
    let mut obj = json!({
        "report": rep,
        "custom_props_updated": custom_props_updated,
        "dry_run": dry_run,
        "destination": sr.map(|r| r.destination.display().to_string())
    });
    if include_action && let Value::Object(map) = &mut obj {
        map.insert("action".to_string(), Value::String("relink".to_string()));
    }
    Ok(obj)
}

fn mcp_cite_repair(
    args: &Value,
    cfg: &WordxConfig,
    input: &Path,
    dest: &Path,
    dry_run: bool,
    write_hashes: &mut Option<WriteHashes>,
    include_action_and_null_bib_style: bool,
) -> Result<Value, String> {
    let unwrap_track_hazards = opt_bool(args, "unwrap_track_hazards", false);
    let harden_bib_style = opt_bool(args, "harden_bib_style", false);
    let commit_opts = mcp_commit_opts(args, cfg, dry_run);
    let has_if_match = commit_opts.expected_sha256.is_some();
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_cite_repair_with_options(
        &mut pkg,
        wordx_cite::RepairOptions {
            unwrap_track_hazards,
        },
    )?;
    let bib_style = if harden_bib_style {
        Some(apply_format_bib_style(
            &mut pkg,
            &FormatBibStyleOptions {
                dry_run,
                ..Default::default()
            },
        )?)
    } else {
        None
    };
    let bib_changes = bib_style
        .as_ref()
        .map(|b| b.styles_updated + b.styles_created)
        .unwrap_or(0);
    let sr = if rep.repairs_applied > 0
        || bib_changes > 0
        || opt_str(args, "output").is_some()
        || has_if_match
    {
        mcp_commit_package(&mut pkg, input, dest, false, commit_opts, write_hashes)?
    } else {
        *write_hashes = Some(WriteHashes::from_commit(dest, dry_run, None));
        None
    };
    let mut obj = json!({
        "report": rep,
        "dry_run": dry_run,
        "destination": sr.map(|r| r.destination.display().to_string())
    });
    if let Value::Object(map) = &mut obj {
        if include_action_and_null_bib_style {
            map.insert("action".to_string(), Value::String("repair".to_string()));
            map.insert(
                "bib_style".to_string(),
                serde_json::to_value(bib_style).map_err(|e| e.to_string())?,
            );
        } else if let Some(bs) = bib_style {
            map.insert(
                "bib_style".to_string(),
                serde_json::to_value(bs).map_err(|e| e.to_string())?,
            );
        }
    }
    Ok(obj)
}

#[cfg(test)]
fn dispatch_tool(
    name: &str,
    args: &Value,
    sandbox: &McpSandbox,
    cfg: &WordxConfig,
    doc_cache: &mut McpDocCache,
) -> Result<Value, String> {
    let mut ignored = None;
    dispatch_tool_with_hashes(name, args, sandbox, cfg, doc_cache, &mut ignored)
}

fn dispatch_tool_with_hashes(
    name: &str,
    args: &Value,
    sandbox: &McpSandbox,
    cfg: &WordxConfig,
    doc_cache: &mut McpDocCache,
    write_hashes: &mut Option<WriteHashes>,
) -> Result<Value, String> {
    match name {
        "wordx_new" => {
            let dest = sandbox.check_write_path(Path::new(req_str(args, "file")?))?;
            let from_dotx = opt_str(args, "from_dotx");
            let from_md = opt_str(args, "from_md");
            let inline_md = opt_str(args, "md");
            if from_dotx.is_some() && (from_md.is_some() || inline_md.is_some()) {
                return Err("cannot specify both 'from_dotx' and 'from_md'/'md'".to_string());
            }
            if from_md.is_some() && inline_md.is_some() {
                return Err("specify only one of 'from_md' or 'md'".to_string());
            }
            let rep = if let Some(dotx_raw) = from_dotx {
                let dotx_path = sandbox.check_read_path(Path::new(dotx_raw))?;
                apply_new_from_dotx(
                    &dest,
                    &dotx_path,
                    opt_bool(args, "clear_body", false),
                    opt_str(args, "title"),
                    opt_str(args, "author"),
                    opt_bool(args, "force", false),
                )?
            } else if from_md.is_some() || inline_md.is_some() {
                let md_path = match from_md {
                    Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                    None => None,
                };
                let preset = opt_str(args, "preset").unwrap_or("blank");
                let paper = opt_str(args, "paper").unwrap_or("a4");
                apply_new_from_md(
                    &dest,
                    md_path.as_deref(),
                    inline_md,
                    preset,
                    paper,
                    opt_str(args, "title"),
                    opt_str(args, "author"),
                    opt_bool(args, "force", false),
                )?
            } else {
                let preset = opt_str(args, "preset").unwrap_or("blank");
                let paper = opt_str(args, "paper").unwrap_or("a4");
                apply_new(
                    &dest,
                    preset,
                    paper,
                    opt_str(args, "title"),
                    opt_str(args, "author"),
                    opt_bool(args, "force", false),
                )?
            };
            serde_json::to_value(rep).map_err(|e| e.to_string())
        }
        "wordx_inspect" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            if opt_bool(args, "fast", false) {
                let rep = build_inspect_report_fast(&file)?;
                return serde_json::to_value(rep).map_err(|e| e.to_string());
            }
            let cached = doc_cache.get_or_load(&file)?;
            if let Some(val) = cached.inspect_report.get() {
                return Ok(val.clone());
            }
            let rep = build_inspect_report_from_cached(
                &file,
                &cached.pkg,
                &cached.doc_xml,
                &cached.doc_index,
            )?;
            let val = serde_json::to_value(rep).map_err(|e| e.to_string())?;
            doc_cache.cache_inspect_report(&cached, val.clone());
            Ok(val)
        }
        "wordx_outline" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let cached = doc_cache.get_or_load(&file)?;
            let rep = build_outline_report(&cached.pkg, opt_str(args, "part"))?;
            serde_json::to_value(rep).map_err(|e| e.to_string())
        }
        "wordx_stats" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let view = wordx_review::StatsView::parse(opt_str(args, "view").unwrap_or("final"))
                .map_err(|e| e.to_string())?;
            let opts = wordx_review::StatsOptions {
                view,
                by_section: opt_bool(args, "by_section", false),
                exclude_tables: opt_bool(args, "exclude_tables", false),
                include_footnotes: opt_bool(args, "include_footnotes", false),
            };
            let filter = StatsFilterOptions {
                body_only: opt_bool(args, "body_only", false),
                exclude_refs: opt_bool(args, "exclude_refs", false),
                exclude_captions: opt_bool(args, "exclude_captions", false),
                exclude_sections: parse_str_list_arg(args, "exclude_sections"),
                section: opt_str(args, "section")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                view,
            };
            let sync_app_xml = opt_bool(args, "sync_app_xml", false);
            let (stats, filtered_meta, dry_run, destination) = if sync_app_xml {
                let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                let (stats, filtered_meta) =
                    build_stats_report_with_filter(&pkg, &opts, Some(&filter))?;
                let dest_raw = opt_str(args, "output")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| input.clone());
                let dest = sandbox.check_write_path(&dest_raw)?;
                let dry_run = opt_bool(args, "dry_run", false);
                apply_stats_sync_app_xml(&mut pkg, &stats)?;
                let sr = mcp_commit_package(
                    &mut pkg,
                    &input,
                    &dest,
                    false,
                    mcp_commit_opts(args, cfg, dry_run),
                    write_hashes,
                )?;
                (
                    stats,
                    filtered_meta,
                    Some(dry_run),
                    sr.map(|r| r.destination.display().to_string()),
                )
            } else {
                let cached = doc_cache.get_or_load(&input)?;
                let (stats, filtered_meta) =
                    build_stats_report_with_filter(&cached.pkg, &opts, Some(&filter))?;
                (stats, filtered_meta, None, None)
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
            serde_json::to_value(rep).map_err(|e| e.to_string())
        }
        "wordx_read" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            if opt_bool(args, "template_inspect", false) {
                let cached = doc_cache.get_or_load(&file)?;
                let rep =
                    apply_template_inspect(&cached.pkg, opt_bool(args, "include_sdt", false))?;
                return serde_json::to_value(rep).map_err(|e| e.to_string());
            }
            let view = parse_view(opt_str(args, "view"))?;
            let part_path = resolve_part_path(opt_str(args, "part"));
            let textbox_mode = opt_str(args, "textbox");
            let has_textbox_selector = opt_usize(args, "textbox_idx").is_some()
                || opt_str(args, "textbox_id").is_some()
                || opt_str(args, "textbox_name").is_some()
                || opt_str(args, "textbox_anchor").is_some();
            let (offset, limit, max_bytes) = parse_pagination_args(args);
            let cached = doc_cache.get_or_load(&file)?;
            let owned_xml: Option<String>;
            let owned_idx: Option<DocumentIndex>;
            let (doc_xml, idx): (&str, &DocumentIndex) = if part_path == "word/document.xml" {
                (&cached.doc_xml, &cached.doc_index)
            } else {
                let part_xml = cached
                    .pkg
                    .read_part_string(&part_path)
                    .map_err(|e| e.to_string())?;
                let parsed = DocumentIndex::parse(&part_xml).map_err(|e| e.to_string())?;
                owned_xml = Some(part_xml);
                owned_idx = Some(parsed);
                (owned_xml.as_deref().unwrap(), owned_idx.as_ref().unwrap())
            };
            if let Some(mode) = textbox_mode {
                match mode {
                    "list" => {
                        let items = list_textboxes(idx);
                        return Ok(json!({
                            "part": part_path,
                            "textboxes": items,
                        }));
                    }
                    "read" => {
                        let selector = TextboxSelector::from_args(
                            opt_usize(args, "textbox_idx"),
                            opt_str(args, "textbox_id"),
                            opt_str(args, "textbox_name"),
                            opt_str(args, "textbox_anchor"),
                        )
                        .map_err(|e| e.to_string())?;
                        let detail = read_textbox(idx, &selector).map_err(|e| e.to_string())?;
                        return serde_json::to_value(detail).map_err(|e| e.to_string());
                    }
                    other => {
                        return Err(format!(
                            "unknown wordx_read textbox mode '{other}' (expected list|read)"
                        ));
                    }
                }
            }
            if has_textbox_selector {
                let selector = TextboxSelector::from_args(
                    opt_usize(args, "textbox_idx"),
                    opt_str(args, "textbox_id"),
                    opt_str(args, "textbox_name"),
                    opt_str(args, "textbox_anchor"),
                )
                .map_err(|e| e.to_string())?;
                let detail = read_textbox(idx, &selector).map_err(|e| e.to_string())?;
                return serde_json::to_value(detail).map_err(|e| e.to_string());
            }
            let scope = parse_mcp_scope_query(args)?;
            let slice_opts = ReadSliceOptions {
                para: opt_str(args, "para"),
                range: opt_str(args, "range"),
                section: opt_str(args, "section"),
                inline_tables: opt_bool(args, "inline_tables", false),
                include_notes: opt_bool(args, "include_notes", false),
                include_comments: opt_bool(args, "include_comments", false),
            };
            let (out, _, _) = build_read_page_with_scope(
                &cached.pkg,
                doc_xml,
                idx,
                view,
                &slice_opts,
                &scope,
                Some(limit),
                Some(offset),
                None,
                Some(max_bytes),
            )?;
            serde_json::to_value(out).map_err(|e| e.to_string())
        }
        "wordx_search" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let pattern = req_str(args, "pattern")?;
            let use_regex = opt_bool(args, "regex", false);
            let view = parse_view(opt_str(args, "view"))?;
            let part_arg = opt_str(args, "part");
            let range_arg = opt_str(args, "range");
            let scope = parse_mcp_scope_query(args)?;
            let (offset, limit, max_bytes) = parse_pagination_args(args);
            let hits = if let Some(cached) = doc_cache.get_if_fresh(&file) {
                search_docx_parts_with_scope(
                    &cached.pkg,
                    Some((&cached.doc_xml, &cached.doc_index)),
                    part_arg,
                    range_arg,
                    &scope,
                    pattern,
                    use_regex,
                    view,
                )?
            } else {
                let pkg = DocxPackage::open(&file).map_err(|e| e.to_string())?;
                search_docx_parts_with_scope(
                    &pkg, None, part_arg, range_arg, &scope, pattern, use_regex, view,
                )?
            };
            let paged = paginate_items(hits, offset, limit, max_bytes);
            serde_json::to_value(paged).map_err(|e| e.to_string())
        }
        "wordx_validate" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let strict = opt_bool(args, "strict", false);
            let cached = doc_cache.get_or_load(&file)?;
            let val = if let Some(v) = cached.validate_report.get() {
                v.clone()
            } else {
                let rep = build_validate_report_from_cached(
                    &cached.pkg,
                    &cached.doc_xml,
                    &cached.doc_index,
                )?;
                let v = serde_json::to_value(rep).map_err(|e| e.to_string())?;
                doc_cache.cache_validate_report(&cached, v.clone());
                v
            };
            if strict {
                let mut out = val;
                let has_warn = !out["warnings"].as_array().is_some_and(|a| a.is_empty())
                    || !out["zotero_track_changes_hazards"]
                        .as_array()
                        .is_some_and(|a| a.is_empty());
                if has_warn {
                    if let Some(obj) = out.as_object_mut() {
                        obj.insert("ok".to_string(), json!(false));
                    }
                }
                Ok(out)
            } else {
                Ok(val)
            }
        }
        "wordx_lint" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let profile = match opt_str(args, "profile") {
                Some("general") => LintProfile::General,
                Some("academic") => LintProfile::Academic,
                Some("nature") => LintProfile::Nature,
                Some("submission") => LintProfile::Submission,
                Some(other) => return Err(format!("unknown lint profile '{other}'")),
                None => cfg.default_profile,
            };
            let scope = parse_mcp_scope_query(args)?;
            let range = opt_str(args, "range");
            let include_doc_issues = opt_bool(args, "include_doc_issues", false);
            let (offset, limit, max_bytes) = parse_pagination_args(args);
            let cached = doc_cache.get_or_load(&file)?;
            let mut issues = build_lint_issues(&cached.pkg, profile)?;
            if !scope.is_empty() || range.is_some() {
                let styles_xml = if cached.pkg.has_part("word/styles.xml") {
                    Some(
                        cached
                            .pkg
                            .read_part_string("word/styles.xml")
                            .map_err(|e| e.to_string())?,
                    )
                } else {
                    None
                };
                let mut allowed_vec = scope
                    .resolve(&cached.doc_xml, styles_xml.as_deref(), &cached.doc_index)
                    .map_err(|e| e.to_string())?;
                if let Some(r) = range {
                    let (rs, re_excl) = parse_range(Some(r), cached.doc_index.paragraphs.len())?;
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
            let summary = LintSummary {
                error: errs,
                warning: warns,
                total: issues.len(),
            };
            let paged = paginate_items(issues, offset, limit, max_bytes);
            let mut val = serde_json::to_value(paged).map_err(|e| e.to_string())?;
            if let Value::Object(ref mut map) = val {
                map.insert(
                    "profile".to_string(),
                    serde_json::to_value(profile).map_err(|e| e.to_string())?,
                );
                map.insert(
                    "summary".to_string(),
                    serde_json::to_value(summary).map_err(|e| e.to_string())?,
                );
            }
            Ok(val)
        }
        "wordx_comments_list" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let action = opt_str(args, "action").unwrap_or("list");
            let cached = doc_cache.get_or_load(&file)?;
            match action {
                "list" => {
                    let (offset, limit, max_bytes) = parse_pagination_args(args);
                    let unresolved_only = opt_bool(args, "unresolved_only", false);
                    let mut comments = if cached.pkg.has_part("word/comments.xml") {
                        let cxml = cached
                            .pkg
                            .read_part_string("word/comments.xml")
                            .map_err(|e| e.to_string())?;
                        let ext_xml = if cached.pkg.has_part("word/commentsExtended.xml") {
                            Some(
                                cached
                                    .pkg
                                    .read_part_string("word/commentsExtended.xml")
                                    .map_err(|e| e.to_string())?,
                            )
                        } else {
                            None
                        };
                        parse_comments_full(&cxml, &cached.doc_xml, ext_xml.as_deref())
                            .map_err(|e| e.to_string())?
                    } else {
                        Vec::new()
                    };
                    if unresolved_only {
                        comments.retain(|c| !c.resolved);
                    }
                    let paged = paginate_items(comments, offset, limit, max_bytes);
                    serde_json::to_value(paged).map_err(|e| e.to_string())
                }
                "export" => {
                    let format = match opt_str(args, "format") {
                        Some(raw) => parse_comment_export_format(raw).map_err(|e| e.to_string())?,
                        None => CommentExportFormat::Md,
                    };
                    let include_resolved = opt_bool(args, "include_resolved", true);
                    let author = opt_str(args, "author").map(ToString::to_string);
                    let export_opts = CommentExportOptions {
                        format,
                        include_resolved,
                        author,
                    };
                    let rep = apply_comments_export(&cached.pkg, &export_opts)?;
                    serde_json::to_value(rep).map_err(|e| e.to_string())
                }
                other => Err(format!(
                    "unknown wordx_comments_list action '{other}' (expected list|export)"
                )),
            }
        }
        "wordx_table_read" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let cached = doc_cache.get_or_load(&file)?;
            if let Some(fmt_raw) = opt_str(args, "format") {
                let fmt = resolve_table_export_format(Some(fmt_raw), None)?;
                let t_idx = opt_usize(args, "table").unwrap_or(0);
                let rep = table_export(&cached.doc_xml, t_idx, fmt).map_err(|e| e.to_string())?;
                return serde_json::to_value(rep).map_err(|e| e.to_string());
            }
            if let Some(t_idx) = opt_usize(args, "table") {
                let tbl = cached
                    .doc_index
                    .tables
                    .get(t_idx)
                    .ok_or_else(|| format!("table index {t_idx} out of range"))?;
                let rows =
                    parse_table_structure(&cached.doc_xml, tbl.span).map_err(|e| e.to_string())?;
                serde_json::to_value(rows).map_err(|e| e.to_string())
            } else {
                #[derive(Serialize)]
                struct TblMeta {
                    index: usize,
                    rows: usize,
                    cols: usize,
                    nesting_depth: usize,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    parent_table_idx: Option<usize>,
                }
                let list: Vec<TblMeta> = cached
                    .doc_index
                    .tables
                    .iter()
                    .map(|t| TblMeta {
                        index: t.index,
                        rows: t.rows,
                        cols: t.cols,
                        nesting_depth: t.nesting_depth,
                        parent_table_idx: t.parent_table_idx,
                    })
                    .collect();
                serde_json::to_value(list).map_err(|e| e.to_string())
            }
        }
        "wordx_cite_list" => {
            let (offset, limit, max_bytes) = parse_pagination_args(args);
            let tags = parse_str_list_arg(args, "tag");
            let item_types = parse_str_list_arg(args, "type");
            let collection = opt_str(args, "collection").map(str::to_string);
            let library = opt_str(args, "library").or_else(|| opt_str(args, "group"));
            let list_libraries = opt_bool(args, "list_libraries", false);
            let recursive = opt_bool(args, "recursive", false);
            let export_arg = opt_str(args, "export");
            let output_arg = opt_str(args, "output");
            let has_lib_filters = opt_str(args, "db").is_some()
                || opt_str(args, "bib").is_some()
                || library.is_some()
                || collection.is_some()
                || recursive
                || !tags.is_empty()
                || !item_types.is_empty();
            if list_libraries {
                let explicit_db = match opt_str(args, "db") {
                    Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                    None => None,
                };
                let (source, libs) =
                    list_zotero_libraries(explicit_db.as_deref(), cfg.zotero_db_path.as_deref())?;
                return Ok(json!({ "source": source, "libraries": libs }));
            }
            if export_arg.is_none() && output_arg.is_some() {
                return Err("'output' requires 'export' ('bib'|'ris'|'json')".to_string());
            }
            if let Some(file_raw) = opt_str(args, "file") {
                if has_lib_filters {
                    return Err(
                        "specify either 'file' or Zotero library filters ('db'/'bib'/'library'/'collection'/'tag'/'type'), not both"
                            .to_string(),
                    );
                }
                let file = sandbox.check_read_path(Path::new(file_raw))?;
                let cached = doc_cache.get_or_load(&file)?;
                if export_arg.is_some() {
                    let out_path = match output_arg {
                        Some(p) => Some(sandbox.check_write_path(Path::new(p))?),
                        None => None,
                    };
                    let fmt = resolve_bib_export_format(export_arg, out_path.as_deref())?;
                    let rep = apply_cite_export_bib(&cached.pkg, fmt)?;
                    if let Some(ref p) = out_path {
                        if fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
                            return Err(format!(
                                "access denied: refusing to write through symbolic link '{}'",
                                p.display()
                            ));
                        }
                        let sha_before = if p.exists() {
                            sha256_file_hex(p).ok()
                        } else {
                            None
                        };
                        if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                        }
                        fs::write(p, rep.content.as_bytes()).map_err(|e| e.to_string())?;
                        *write_hashes = Some(WriteHashes {
                            sha256_before: sha_before,
                            sha256_after: Some(sha256_hex(rep.content.as_bytes())),
                        });
                    }
                    let mut v = serde_json::to_value(&rep).map_err(|e| e.to_string())?;
                    if let (Some(p), Value::Object(obj)) = (out_path, &mut v) {
                        obj.insert("output".to_string(), Value::String(p.display().to_string()));
                    }
                    Ok(v)
                } else {
                    let cites = detect_package_citations(&cached.pkg)?;
                    let paged = paginate_items(cites, offset, limit, max_bytes);
                    serde_json::to_value(paged).map_err(|e| e.to_string())
                }
            } else if export_arg.is_some() {
                Err("missing required string argument 'file' when 'export' is set".to_string())
            } else if has_lib_filters {
                let explicit_db = match opt_str(args, "db") {
                    Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                    None => None,
                };
                let bib_file = match opt_str(args, "bib") {
                    Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                    None => None,
                };
                let filter = ZoteroSearchFilter {
                    collection,
                    recursive,
                    tags,
                    item_types,
                };
                let (_, hits) = search_citations_data_with_bbt_and_library(
                    "",
                    limit.max(50),
                    explicit_db.as_deref(),
                    cfg.zotero_db_path.as_deref(),
                    bib_file.as_deref(),
                    &filter,
                    false,
                    None,
                    library,
                )?;
                let paged = paginate_items(hits, offset, limit, max_bytes);
                serde_json::to_value(paged).map_err(|e| e.to_string())
            } else {
                Err(
                    "missing required string argument 'file' (or Zotero library filter)"
                        .to_string(),
                )
            }
        }
        "wordx_cite_db_info" => {
            let explicit_db = match opt_str(args, "db") {
                Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                None => None,
            };
            let backend = ZoteroSqliteBackend::discover_and_open(
                explicit_db.as_deref(),
                cfg.zotero_db_path.as_deref(),
            )
            .map_err(|e| e.to_string())?;
            let info = backend.db_info().map_err(|e| e.to_string())?;
            if opt_bool(args, "list_libraries", false) {
                let libraries = backend.list_libraries().map_err(|e| e.to_string())?;
                Ok(json!({ "db_info": info, "libraries": libraries }))
            } else {
                serde_json::to_value(info).map_err(|e| e.to_string())
            }
        }
        "wordx_cite_search" => {
            let explicit_db = match opt_str(args, "db") {
                Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                None => None,
            };
            if opt_bool(args, "list_libraries", false) {
                let (source, libraries) =
                    list_zotero_libraries(explicit_db.as_deref(), cfg.zotero_db_path.as_deref())?;
                return Ok(json!({ "source": source, "libraries": libraries }));
            }
            let query = opt_str(args, "query").unwrap_or("");
            let limit = opt_usize(args, "limit").unwrap_or(10);
            let bib_file = match opt_str(args, "bib") {
                Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                None => None,
            };
            let use_bbt = opt_bool(args, "bbt", false);
            let bbt_url = opt_str(args, "bbt_url")
                .map(validate_mcp_bbt_url)
                .transpose()?;
            let library = opt_str(args, "library").or_else(|| opt_str(args, "group"));
            let filter = ZoteroSearchFilter {
                collection: opt_str(args, "collection").map(str::to_string),
                recursive: opt_bool(args, "recursive", false),
                tags: parse_str_list_arg(args, "tag"),
                item_types: parse_str_list_arg(args, "type"),
            };
            let (source, hits, wal_warning) = search_citations_data_with_bbt_library_and_wal(
                query,
                limit,
                explicit_db.as_deref(),
                cfg.zotero_db_path.as_deref(),
                bib_file.as_deref(),
                &filter,
                use_bbt,
                bbt_url,
                library,
            )?;
            if wal_warning {
                Ok(json!({
                    "source": source,
                    "hits": hits,
                    "warnings": [ZOTERO_WAL_UNCHECKPOINTED_WARNING]
                }))
            } else {
                Ok(json!({ "source": source, "hits": hits }))
            }
        }
        "wordx_cite_audit" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let explicit_db = match opt_str(args, "db") {
                Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                None => None,
            };
            let bib_file = match opt_str(args, "bib") {
                Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                None => None,
            };
            let collection = opt_str(args, "collection");
            let library = opt_str(args, "library").or_else(|| opt_str(args, "group"));
            let check_db_uri_drift = opt_bool(args, "check_db_uri_drift", false);
            let cached = doc_cache.get_or_load(&file)?;
            let (rep, wal_warning) = apply_cite_audit_in_library_with_wal_and_options(
                &cached.pkg,
                explicit_db.as_deref(),
                cfg.zotero_db_path.as_deref(),
                bib_file.as_deref(),
                collection,
                library,
                CitationAuditOptions { check_db_uri_drift },
            )?;
            let mut val = serde_json::to_value(rep).map_err(|e| e.to_string())?;
            if wal_warning && let Some(obj) = val.as_object_mut() {
                obj.insert(
                    "warnings".to_string(),
                    json!([ZOTERO_WAL_UNCHECKPOINTED_WARNING]),
                );
            }
            Ok(val)
        }
        "wordx_figure_list" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let cached = doc_cache.get_or_load(&file)?;
            let run_audit = opt_bool(args, "audit", false)
                || args.get("source_dir").is_some_and(|v| !v.is_null())
                || args.get("min_dpi").is_some_and(|v| !v.is_null())
                || opt_bool(args, "require_opaque", false);
            if run_audit {
                let source_dir = opt_str(args, "source_dir")
                    .map(|sd| sandbox.check_read_path(Path::new(sd)))
                    .transpose()?;
                let min_dpi = args
                    .get("min_dpi")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(300.0);
                let require_opaque = opt_bool(args, "require_opaque", false);
                let rep = apply_figure_audit_with_opts(
                    &cached.pkg,
                    source_dir.as_deref(),
                    &FigureAuditExtendedOptions {
                        min_dpi,
                        require_opaque,
                        require_alt_text: true,
                        check_margin_overflow: true,
                    },
                )?;
                serde_json::to_value(rep).map_err(|e| e.to_string())
            } else {
                let rels_xml = cached
                    .pkg
                    .read_part_string("word/_rels/document.xml.rels")
                    .ok();
                let figs = list_figures(&cached.doc_xml, rels_xml.as_deref())
                    .map_err(|e| e.to_string())?;
                serde_json::to_value(figs).map_err(|e| e.to_string())
            }
        }
        "wordx_format_inspect" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let cached = doc_cache.get_or_load(&file)?;
            let action = opt_str(args, "action").unwrap_or("inspect");
            let settings_xml = if cached.pkg.has_part("word/settings.xml") {
                cached.pkg.read_part_string("word/settings.xml").ok()
            } else {
                None
            };
            match action {
                "inspect" => {
                    let scope = parse_mcp_scope_query(args)?;
                    let range = opt_str(args, "range");
                    if range.is_some() && !scope.is_empty() {
                        return Err(
                            "specify either range or scope filters (para/section/style/contains/body_only/headings_only/tables_only), not both"
                                .to_string(),
                        );
                    }
                    let range_tuple = match range {
                        Some(r) => Some(parse_range(Some(r), cached.doc_index.paragraphs.len())?),
                        None => None,
                    };
                    let mut rep = inspect_formatting_with_settings(
                        &cached.doc_xml,
                        settings_xml.as_deref(),
                        &cached.doc_index,
                        range_tuple,
                    )
                    .map_err(|e| e.to_string())?;
                    if !scope.is_empty() {
                        let styles_xml = if cached.pkg.has_part("word/styles.xml") {
                            cached.pkg.read_part_string("word/styles.xml").ok()
                        } else {
                            None
                        };
                        let target_set: BTreeSet<usize> = scope
                            .resolve(&cached.doc_xml, styles_xml.as_deref(), &cached.doc_index)
                            .map_err(|e| e.to_string())?
                            .into_iter()
                            .collect();
                        rep.paragraphs.retain(|p| target_set.contains(&p.index));
                    }
                    serde_json::to_value(rep).map_err(|e| e.to_string())
                }
                "sections" => {
                    let sections =
                        list_sections_with_settings(&cached.doc_xml, settings_xml.as_deref())
                            .map_err(|e| e.to_string())?;
                    serde_json::to_value(sections).map_err(|e| e.to_string())
                }
                "styles" => {
                    let styles = if cached.pkg.has_part("word/styles.xml") {
                        let styles_xml = cached
                            .pkg
                            .read_part_string("word/styles.xml")
                            .map_err(|e| e.to_string())?;
                        list_styles(&styles_xml).map_err(|e| e.to_string())?
                    } else {
                        Vec::new()
                    };
                    serde_json::to_value(styles).map_err(|e| e.to_string())
                }
                "fonts" => {
                    let rep = apply_format_fonts(&cached.pkg)?;
                    serde_json::to_value(rep).map_err(|e| e.to_string())
                }
                other => Err(format!(
                    "unknown wordx_format_inspect action '{other}' (expected inspect|sections|styles|fonts)"
                )),
            }
        }
        "wordx_math_render" => match opt_str(args, "action") {
            Some("list") => {
                let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
                let part = opt_str(args, "part");
                let scope = parse_mcp_scope_query(args)?;
                let cached = doc_cache.get_or_load(&file)?;
                let entries = list_math_entries_with_scope(&cached.pkg, part, &scope)?;
                serde_json::to_value(entries).map_err(|e| e.to_string())
            }
            Some("replace") => {
                let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
                let dest_raw = opt_str(args, "output")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| input.clone());
                let dest = sandbox.check_write_path(&dest_raw)?;
                let dry_run = opt_bool(args, "dry_run", false);
                let part_path = resolve_part_path(opt_str(args, "part"));
                let new_latex = opt_str(args, "new_latex")
                    .or_else(|| opt_str(args, "latex"))
                    .ok_or_else(|| {
                        "missing required string argument 'latex' (or 'new_latex')".to_string()
                    })?;
                let display_override = match (
                    args.get("display").and_then(Value::as_bool),
                    opt_bool(args, "inline", false),
                ) {
                    (Some(true), true) => {
                        return Err(
                            "specify either display=true or inline=true, not both".to_string()
                        );
                    }
                    (Some(b), false) => Some(b),
                    (None | Some(false), true) => Some(false),
                    (None, false) => None,
                };
                let track = opt_bool(args, "track", false);
                let author = opt_str(args, "author").unwrap_or(&cfg.author);
                let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                let xml = pkg
                    .read_part_string(&part_path)
                    .map_err(|e| e.to_string())?;
                let selector = parse_math_selector(
                    opt_usize(args, "index"),
                    opt_str(args, "para"),
                    opt_usize(args, "nth"),
                    opt_str(args, "find"),
                    &xml,
                )?;
                let (updated, rep) =
                    replace_math_span(&xml, &selector, new_latex, display_override, track, author)
                        .map_err(|e| e.to_string())?;
                pkg.set_part_string(&part_path, &updated);
                let sr = mcp_commit_package(
                    &mut pkg,
                    &input,
                    &dest,
                    track,
                    mcp_commit_opts(args, cfg, dry_run),
                    write_hashes,
                )?;
                Ok(json!({
                    "action": "replace",
                    "part": part_path,
                    "report": rep,
                    "dry_run": dry_run,
                    "destination": sr.map(|r| r.destination.display().to_string())
                }))
            }
            Some("delete") => {
                let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
                let dest_raw = opt_str(args, "output")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| input.clone());
                let dest = sandbox.check_write_path(&dest_raw)?;
                let dry_run = opt_bool(args, "dry_run", false);
                let part_path = resolve_part_path(opt_str(args, "part"));
                let track = opt_bool(args, "track", false);
                let author = opt_str(args, "author").unwrap_or(&cfg.author);
                let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                let xml = pkg
                    .read_part_string(&part_path)
                    .map_err(|e| e.to_string())?;
                let selector = parse_math_selector(
                    opt_usize(args, "index"),
                    opt_str(args, "para"),
                    opt_usize(args, "nth"),
                    opt_str(args, "find"),
                    &xml,
                )?;
                let (updated, rep) =
                    delete_math_span(&xml, &selector, track, author).map_err(|e| e.to_string())?;
                pkg.set_part_string(&part_path, &updated);
                let sr = mcp_commit_package(
                    &mut pkg,
                    &input,
                    &dest,
                    track,
                    mcp_commit_opts(args, cfg, dry_run),
                    write_hashes,
                )?;
                Ok(json!({
                    "action": "delete",
                    "part": part_path,
                    "report": rep,
                    "dry_run": dry_run,
                    "destination": sr.map(|r| r.destination.display().to_string())
                }))
            }
            Some("insert_numbered") => mcp_math_insert_numbered(args, sandbox, cfg, write_hashes),
            None | Some("render") => {
                if args.get("file").is_some() {
                    return mcp_math_insert_numbered(args, sandbox, cfg, write_hashes);
                }
                let latex = req_str(args, "latex")?;
                if opt_bool(args, "numbered", false) {
                    return Err(
                        "missing required string argument 'file' when numbered=true".to_string()
                    );
                }
                let (clean_latex, delim_display) =
                    strip_outer_math_delimiters(latex).map_err(|e| e.to_string())?;
                let display = match (args.get("display"), opt_bool(args, "inline", false)) {
                    (Some(Value::Bool(true)), true) => {
                        return Err("cannot set both 'display=true' and 'inline=true'".to_string());
                    }
                    (Some(Value::Bool(b)), false) => *b,
                    (None | Some(Value::Null), true) | (Some(Value::Bool(false)), true) => false,
                    (None | Some(Value::Null), false) => delim_display.unwrap_or(false),
                    _ => {
                        return Err("invalid 'display' (expected boolean)".to_string());
                    }
                };
                let omml =
                    compile_latex_to_omml(clean_latex, display).map_err(|e| e.to_string())?;
                let issues = lint_omml(&omml);
                if let Some(fatal) = issues
                    .iter()
                    .find(|i| matches!(i.code.as_str(), "OMML002" | "OMML003"))
                {
                    return Err(format!("generated OMML failed lint: {}", fatal.message));
                }
                Ok(json!({ "omml": omml, "display": display }))
            }
            Some(other) => Err(format!(
                "unknown wordx_math_render action '{other}' (expected render|insert_numbered|list|replace|delete)"
            )),
        },
        "wordx_edit_replace_text" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            if let Some(tpl_action) = opt_str(args, "template_action") {
                match tpl_action {
                    "inspect" => {
                        let cached = doc_cache.get_or_load(&input)?;
                        let rep = apply_template_inspect(
                            &cached.pkg,
                            opt_bool(args, "include_sdt", false),
                        )?;
                        return serde_json::to_value(rep).map_err(|e| e.to_string());
                    }
                    "fill" => {}
                    other => {
                        return Err(format!(
                            "unknown template_action '{other}' (expected inspect|fill)"
                        ));
                    }
                }
            }
            if opt_str(args, "template_action") == Some("fill")
                || args.get("template_data").is_some()
                || opt_str(args, "template_data_file").is_some()
            {
                let dest_raw = opt_str(args, "output")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| input.clone());
                let dest = sandbox.check_write_path(&dest_raw)?;
                let dry_run = opt_bool(args, "dry_run", false);
                let track = opt_bool(args, "track", false);
                let author = opt_str(args, "author").unwrap_or(&cfg.author);
                let data: TemplateValue = if let Some(d) = args.get("template_data") {
                    serde_json::from_value(d.clone())
                        .map_err(|e| format!("invalid 'template_data': {e}"))?
                } else if let Some(data_file) = opt_str(args, "template_data_file") {
                    let df_path = sandbox.check_read_path(Path::new(data_file))?;
                    let raw = read_text_bom_aware(&df_path, "template_data_file")?;
                    serde_json::from_str(&raw)
                        .map_err(|e| format!("invalid JSON in '{}': {e}", df_path.display()))?
                } else {
                    return Err(
                        "missing required argument 'template_data' or 'template_data_file'"
                            .to_string(),
                    );
                };
                let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                let tpl_opts = TemplateFillOptions {
                    strict: opt_bool(args, "strict", false),
                    rich: opt_bool(args, "rich", false),
                    track_changes: track,
                    author: author.to_string(),
                    date_iso: None,
                    include_sdt: opt_bool(args, "include_sdt", false),
                };
                let rep = apply_template_fill(&mut pkg, &data, &tpl_opts)?;
                let save_rep = mcp_commit_package(
                    &mut pkg,
                    &input,
                    &dest,
                    track,
                    mcp_commit_opts(args, cfg, dry_run),
                    write_hashes,
                )?;
                return Ok(json!({
                    "report": rep,
                    "dry_run": dry_run,
                    "destination": save_rep.map(|r| r.destination.display().to_string())
                }));
            }
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let track = opt_bool(args, "track", false);
            let author = opt_str(args, "author").unwrap_or(&cfg.author);
            let part_path = resolve_part_path(opt_str(args, "part"));
            let has_textbox_selector = opt_usize(args, "textbox_idx").is_some()
                || opt_str(args, "textbox_id").is_some()
                || opt_str(args, "textbox_name").is_some()
                || opt_str(args, "textbox_anchor").is_some();

            let opts = EditOptions {
                track_changes: track,
                author: author.to_string(),
                date_iso: None,
                mode: if opt_bool(args, "plain", false) {
                    RichMode::Plain
                } else {
                    RichMode::Markup
                },
                allow_citation_delete: false,
                word_diff: opt_bool(args, "word_diff", true),
                preserve_heading_props: false,
            };

            if has_textbox_selector {
                if opt_str(args, "para").is_some() || opt_str(args, "anchor").is_some() {
                    return Err(
                        "specify either para/anchor OR textbox_* selector, not both".to_string()
                    );
                }
                let selector = TextboxSelector::from_args(
                    opt_usize(args, "textbox_idx"),
                    opt_str(args, "textbox_id"),
                    opt_str(args, "textbox_name"),
                    opt_str(args, "textbox_anchor"),
                )
                .map_err(|e| e.to_string())?;
                let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                let rep = apply_textbox_replace(
                    &mut pkg,
                    &part_path,
                    &selector,
                    opt_str(args, "old"),
                    req_str(args, "new")?,
                    opt_bool(args, "all", false),
                    &opts,
                )?;
                let save_rep = mcp_commit_package(
                    &mut pkg,
                    &input,
                    &dest,
                    track,
                    mcp_commit_opts(args, cfg, dry_run),
                    write_hashes,
                )?;
                return Ok(json!({
                    "report": rep,
                    "dry_run": dry_run,
                    "destination": save_rep.map(|r| r.destination.display().to_string())
                }));
            }

            let selector = ParaSelector::from_args(opt_str(args, "para"), opt_str(args, "anchor"))
                .map_err(|e| e.to_string())?;

            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let doc_xml = pkg
                .read_part_string(&part_path)
                .map_err(|e| e.to_string())?;
            let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
            let rt_opts = ReplaceTextOptions {
                base: opts,
                include_sdt: opt_bool(args, "include_sdt", false),
                preserve_vert_align: opt_bool(args, "preserve_vert_align", false),
            };
            let (updated, rep) = edit_replace_text_detailed(
                &doc_xml,
                &idx,
                &selector,
                req_str(args, "old")?,
                req_str(args, "new")?,
                opt_bool(args, "all", false),
                &rt_opts,
            )
            .map_err(|e| e.to_string())?;
            if part_path != "word/document.xml" {
                let updated_idx = DocumentIndex::parse(&updated).map_err(|e| e.to_string())?;
                if !updated_idx.ignorable_ok {
                    return Err(format!(
                        "{part_path} failed mc:Ignorable check after edit: {:?}",
                        updated_idx.missing_ignorable_prefixes
                    ));
                }
            }
            pkg.set_part_string(&part_path, &updated);
            let save_rep = mcp_commit_package(
                &mut pkg,
                &input,
                &dest,
                track,
                mcp_commit_opts(args, cfg, dry_run),
                write_hashes,
            )?;
            Ok(json!({
                "report": rep,
                "dry_run": dry_run,
                "destination": save_rep.map(|r| r.destination.display().to_string())
            }))
        }
        "wordx_edit_insert_paragraph" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let track = opt_bool(args, "track", false);
            let author = opt_str(args, "author").unwrap_or(&cfg.author);

            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            if let Some(action) = opt_str(args, "action") {
                match action {
                    "insert" => {}
                    "split_para" => {
                        let part_path = resolve_part_path(opt_str(args, "part"));
                        let selector =
                            ParaSelector::from_args(opt_str(args, "para"), opt_str(args, "anchor"))
                                .map_err(|e| e.to_string())?;
                        let after_str = opt_str(args, "after");
                        let before_str = opt_str(args, "before");
                        if after_str.is_some() && before_str.is_some() {
                            return Err("specify either 'after' or 'before', not both".to_string());
                        }
                        let (split_anchor, before) = if let Some(b) = before_str {
                            (Some(b.to_string()), true)
                        } else if let Some(a) = after_str {
                            (Some(a.to_string()), false)
                        } else {
                            (None, opt_bool(args, "before", false))
                        };
                        let split_opts = SplitParaOptions {
                            anchor: split_anchor,
                            occurrence: opt_usize(args, "occurrence"),
                            before,
                            char_offset: opt_usize(args, "at_char"),
                            track_changes: track,
                            author: author.to_string(),
                            date_iso: None,
                            preserve_heading_props: opt_bool(args, "preserve_heading_props", false),
                        };
                        let doc_xml = pkg
                            .read_part_string(&part_path)
                            .map_err(|e| e.to_string())?;
                        let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
                        let (updated, rep) =
                            edit_split_paragraph(&doc_xml, &idx, &selector, &split_opts)
                                .map_err(|e| e.to_string())?;
                        if part_path != "word/document.xml" {
                            let updated_idx =
                                DocumentIndex::parse(&updated).map_err(|e| e.to_string())?;
                            if !updated_idx.ignorable_ok {
                                return Err(format!(
                                    "{part_path} failed mc:Ignorable check after edit: {:?}",
                                    updated_idx.missing_ignorable_prefixes
                                ));
                            }
                        }
                        pkg.set_part_string(&part_path, &updated);
                        let save_rep = mcp_commit_package(
                            &mut pkg,
                            &input,
                            &dest,
                            track,
                            mcp_commit_opts(args, cfg, dry_run),
                            write_hashes,
                        )?;
                        return Ok(json!({
                            "action": "split_para",
                            "report": rep,
                            "dry_run": dry_run,
                            "destination": save_rep.map(|r| r.destination.display().to_string())
                        }));
                    }
                    other => {
                        return Err(format!(
                            "unknown wordx_edit_insert_paragraph action '{other}' (expected insert|split_para)"
                        ));
                    }
                }
            }
            if opt_str(args, "md").is_some() || opt_str(args, "md_file").is_some() {
                let md_file = match opt_str(args, "md_file") {
                    Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                    None => None,
                };
                let after = opt_str(args, "after")
                    .or_else(|| opt_str(args, "para"))
                    .or_else(|| opt_str(args, "anchor"));
                let rep = apply_edit_append_md_ext(
                    &mut pkg,
                    opt_str(args, "md"),
                    md_file.as_deref(),
                    after,
                    track,
                    author,
                )?;
                let save_rep = mcp_commit_package(
                    &mut pkg,
                    &input,
                    &dest,
                    track,
                    mcp_commit_opts(args, cfg, dry_run),
                    write_hashes,
                )?;
                return Ok(json!({
                    "report": AppendMdReportJson::from(rep),
                    "dry_run": dry_run,
                    "destination": save_rep.map(|r| r.destination.display().to_string())
                }));
            }

            let before = match opt_str(args, "position").unwrap_or("after") {
                "before" => true,
                "after" => false,
                other => {
                    return Err(format!(
                        "unknown position '{other}' (expected after|before)"
                    ));
                }
            };
            let selector = ParaSelector::from_args(opt_str(args, "para"), opt_str(args, "anchor"))
                .map_err(|e| e.to_string())?;
            let doc_xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
            let opts = EditOptions {
                track_changes: track,
                author: author.to_string(),
                date_iso: None,
                mode: if opt_bool(args, "plain", false) {
                    RichMode::Plain
                } else {
                    RichMode::Markup
                },
                allow_citation_delete: false,
                word_diff: opt_bool(args, "word_diff", true),
                preserve_heading_props: opt_bool(args, "preserve_heading_props", false),
            };
            let (updated, rep) = edit_insert_paragraph(
                &doc_xml,
                &idx,
                &selector,
                before,
                req_str(args, "text")?,
                &opts,
            )
            .map_err(|e| e.to_string())?;
            pkg.set_part_string("word/document.xml", &updated);
            let save_rep = mcp_commit_package(
                &mut pkg,
                &input,
                &dest,
                track,
                mcp_commit_opts(args, cfg, dry_run),
                write_hashes,
            )?;
            Ok(json!({
                "report": rep,
                "dry_run": dry_run,
                "destination": save_rep.map(|r| r.destination.display().to_string())
            }))
        }
        "wordx_edit_delete_paragraph" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let track = opt_bool(args, "track", false);
            let author = opt_str(args, "author").unwrap_or(&cfg.author);
            let selector = ParaSelector::from_args(opt_str(args, "para"), opt_str(args, "anchor"))
                .map_err(|e| e.to_string())?;

            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let doc_xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
            let opts = EditOptions {
                track_changes: track,
                author: author.to_string(),
                date_iso: None,
                mode: RichMode::Plain,
                allow_citation_delete: opt_bool(args, "allow_citation_delete", false),
                word_diff: true,
                preserve_heading_props: false,
            };
            let (updated, rep) = edit_delete_paragraph(&doc_xml, &idx, &selector, &opts)
                .map_err(|e| e.to_string())?;
            pkg.set_part_string("word/document.xml", &updated);
            let save_rep = mcp_commit_package(
                &mut pkg,
                &input,
                &dest,
                track,
                mcp_commit_opts(args, cfg, dry_run),
                write_hashes,
            )?;
            Ok(json!({
                "report": rep,
                "dry_run": dry_run,
                "destination": save_rep.map(|r| r.destination.display().to_string())
            }))
        }
        "wordx_table_edit" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let track = opt_bool(args, "track", false);
            let author = opt_str(args, "author").unwrap_or(&cfg.author);
            let action = req_str(args, "action")?;

            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let commit_opts = mcp_commit_opts(args, cfg, dry_run);

            match action {
                "set_cell" | "append_row" | "checkbox" => {
                    let doc_xml = pkg
                        .read_part_string("word/document.xml")
                        .map_err(|e| e.to_string())?;
                    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
                    let opts = EditOptions {
                        track_changes: track,
                        author: author.to_string(),
                        date_iso: None,
                        mode: if opt_bool(args, "markup", false) {
                            RichMode::Markup
                        } else {
                            RichMode::Plain
                        },
                        allow_citation_delete: false,
                        word_diff: true,
                        preserve_heading_props: false,
                    };

                    let (updated, rep) =
                        match action {
                            "set_cell" => {
                                let table = opt_usize(args, "table")
                                    .ok_or_else(|| "missing 'table' for set_cell".to_string())?;
                                let row = opt_usize(args, "row")
                                    .ok_or_else(|| "missing 'row' for set_cell".to_string())?;
                                let col = opt_usize(args, "col")
                                    .ok_or_else(|| "missing 'col' for set_cell".to_string())?;
                                let text = req_str(args, "text")?;
                                table_set_cell(&doc_xml, &idx, table, row, col, text, &opts)
                                    .map_err(|e| e.to_string())?
                            }
                            "append_row" => {
                                let table = opt_usize(args, "table")
                                    .ok_or_else(|| "missing 'table' for append_row".to_string())?;
                                let cells_arr = args
                                    .get("cells")
                                    .and_then(|v| v.as_array())
                                    .ok_or_else(|| {
                                        "missing string array 'cells' for append_row".to_string()
                                    })?;
                                let cells: Vec<String> = cells_arr
                                    .iter()
                                    .filter_map(|v| v.as_str().map(str::to_string))
                                    .collect();
                                table_append_row(&doc_xml, &idx, table, &cells, &opts)
                                    .map_err(|e| e.to_string())?
                            }
                            "checkbox" => {
                                let label = req_str(args, "label")?;
                                let checked =
                                    args.get("checked").and_then(|v| v.as_bool()).ok_or_else(
                                        || "missing boolean 'checked' for checkbox".to_string(),
                                    )?;
                                toggle_checkbox(&doc_xml, &idx, label, checked, &opts)
                                    .map_err(|e| e.to_string())?
                            }
                            _ => unreachable!(),
                        };
                    pkg.set_part_string("word/document.xml", &updated);
                    let save_rep = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        track,
                        commit_opts,
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": save_rep.map(|r| r.destination.display().to_string())
                    }))
                }
                "insert_row" => {
                    let table = opt_usize(args, "table").unwrap_or(0);
                    let before_row = opt_usize(args, "before_row")
                        .or_else(|| opt_usize(args, "row"))
                        .ok_or_else(|| "missing 'before_row' for insert_row".to_string())?;
                    let cells_arr = args
                        .get("cells")
                        .and_then(|v| v.as_array())
                        .ok_or_else(|| "missing string array 'cells' for insert_row".to_string())?;
                    let cells: Vec<String> = cells_arr
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect();
                    let rep = apply_table_insert_row(
                        &mut pkg,
                        table,
                        before_row,
                        &cells,
                        opt_bool(args, "markup", false),
                        track,
                        author,
                    )?;
                    let save_rep = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        track,
                        commit_opts,
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": save_rep.map(|r| r.destination.display().to_string())
                    }))
                }
                "delete_row" => {
                    let table = opt_usize(args, "table").unwrap_or(0);
                    let row = opt_usize(args, "row")
                        .ok_or_else(|| "missing 'row' for delete_row".to_string())?;
                    let allow_citation_delete = opt_bool(args, "allow_citation_delete", false);
                    let rep = apply_table_delete_row_tracked(
                        &mut pkg,
                        table,
                        row,
                        allow_citation_delete,
                        track,
                        author,
                    )?;
                    let save_rep = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        track,
                        commit_opts,
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": save_rep.map(|r| r.destination.display().to_string())
                    }))
                }
                "convert_to_text" => {
                    let table = opt_usize(args, "table").unwrap_or(0);
                    let rep = apply_table_convert_to_text(&mut pkg, table)?;
                    let save_rep = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        commit_opts,
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": save_rep.map(|r| r.destination.display().to_string())
                    }))
                }
                "style" => {
                    let table = opt_usize(args, "table").unwrap_or(0);
                    let preset = opt_str(args, "preset").unwrap_or("three-line");
                    let repeat_header = opt_bool(args, "repeat_header", true);
                    let cant_split = opt_bool(args, "cant_split", true);
                    let rep = apply_table_style_with_opts(
                        &mut pkg,
                        table,
                        preset,
                        repeat_header,
                        cant_split,
                    )?;
                    let save_rep = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        commit_opts,
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": save_rep.map(|r| r.destination.display().to_string())
                    }))
                }
                "sync" => {
                    let scope = opt_str(args, "scope").unwrap_or("main");
                    let numbering = opt_str(args, "numbering");
                    let chapter = opt_str(args, "chapter");
                    let custom_label = opt_str(args, "custom_label");
                    let cross_docs = collect_sandbox_cross_docs(args, sandbox, dry_run)?;
                    let rep = apply_table_sync(
                        &mut pkg,
                        scope,
                        numbering,
                        chapter,
                        custom_label,
                        track,
                        author,
                    )?;
                    let save_rep = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        track,
                        commit_opts.clone(),
                        write_hashes,
                    )?;
                    let cross_reports = if cross_docs.is_empty() {
                        Vec::new()
                    } else {
                        let parsed_scope = TableScope::parse(scope).map_err(|e| e.to_string())?;
                        let xref_opts = build_xref_opts(numbering, chapter, custom_label)?;
                        apply_cross_docs_renumber(
                            &cross_docs,
                            "table",
                            &rep.number_mapping,
                            &CrossDocRenumberOptions {
                                table_scope: Some(parsed_scope),
                                numbering: xref_opts.numbering,
                                chapter: xref_opts.chapter,
                                custom_label: xref_opts.custom_label,
                                track_changes: track,
                                author: author.to_string(),
                                ..Default::default()
                            },
                            &commit_opts,
                        )?
                    };
                    let mut val = json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": save_rep.map(|r| r.destination.display().to_string())
                    });
                    if !cross_reports.is_empty() {
                        val["cross_docs"] =
                            serde_json::to_value(cross_reports).map_err(|e| e.to_string())?;
                    }
                    Ok(val)
                }
                "reorder" => {
                    let scope = opt_str(args, "scope").unwrap_or("main");
                    let numbering = opt_str(args, "numbering");
                    let chapter = opt_str(args, "chapter");
                    let custom_label = opt_str(args, "custom_label");
                    let cross_docs = collect_sandbox_cross_docs(args, sandbox, dry_run)?;
                    let rep = apply_table_reorder(
                        &mut pkg,
                        scope,
                        opt_str(args, "order"),
                        opt_str(args, "delete"),
                        numbering,
                        chapter,
                        custom_label,
                        track,
                        author,
                    )?;
                    let save_rep = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        track,
                        commit_opts.clone(),
                        write_hashes,
                    )?;
                    let cross_reports = if cross_docs.is_empty() {
                        Vec::new()
                    } else {
                        let parsed_scope = TableScope::parse(scope).map_err(|e| e.to_string())?;
                        let xref_opts = build_xref_opts(numbering, chapter, custom_label)?;
                        apply_cross_docs_renumber(
                            &cross_docs,
                            "table",
                            &rep.sync.number_mapping,
                            &CrossDocRenumberOptions {
                                deleted_numbers: rep.deleted.clone(),
                                table_scope: Some(parsed_scope),
                                numbering: xref_opts.numbering,
                                chapter: xref_opts.chapter,
                                custom_label: xref_opts.custom_label,
                                track_changes: track,
                                author: author.to_string(),
                                ..Default::default()
                            },
                            &commit_opts,
                        )?
                    };
                    let mut val = json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": save_rep.map(|r| r.destination.display().to_string())
                    });
                    if !cross_reports.is_empty() {
                        val["cross_docs"] =
                            serde_json::to_value(cross_reports).map_err(|e| e.to_string())?;
                    }
                    Ok(val)
                }
                "link" => {
                    let scope = opt_str(args, "scope").unwrap_or("main");
                    let rep = apply_table_link(
                        &mut pkg,
                        scope,
                        opt_str(args, "numbering"),
                        opt_str(args, "custom_label"),
                    )?;
                    let save_rep = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        commit_opts,
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": save_rep.map(|r| r.destination.display().to_string())
                    }))
                }
                "merge" => {
                    let table = opt_usize(args, "table").unwrap_or(0);
                    let r1 = opt_usize(args, "r1")
                        .ok_or_else(|| "missing 'r1' for merge".to_string())?;
                    let c1 = opt_usize(args, "c1")
                        .ok_or_else(|| "missing 'c1' for merge".to_string())?;
                    let r2 = opt_usize(args, "r2")
                        .ok_or_else(|| "missing 'r2' for merge".to_string())?;
                    let c2 = opt_usize(args, "c2")
                        .ok_or_else(|| "missing 'c2' for merge".to_string())?;
                    let rep = apply_table_merge(&mut pkg, table, r1, c1, r2, c2)?;
                    let save_rep = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        commit_opts,
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": save_rep.map(|r| r.destination.display().to_string())
                    }))
                }
                "split" => {
                    let table = opt_usize(args, "table").unwrap_or(0);
                    let row = opt_usize(args, "row")
                        .ok_or_else(|| "missing 'row' for split".to_string())?;
                    let col = opt_usize(args, "col")
                        .ok_or_else(|| "missing 'col' for split".to_string())?;
                    let rep = apply_table_split(&mut pkg, table, row, col)?;
                    let save_rep = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        commit_opts,
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": save_rep.map(|r| r.destination.display().to_string())
                    }))
                }
                "widths" => {
                    let table = opt_usize(args, "table").unwrap_or(0);
                    let percent = opt_bool(args, "percent", false);
                    let widths: Vec<u32> = if let Some(arr) =
                        args.get("widths").and_then(|v| v.as_array())
                    {
                        let mut out = Vec::with_capacity(arr.len());
                        for v in arr {
                            let n = v.as_u64().ok_or_else(|| {
                                "widths array entries must be positive integers".to_string()
                            })?;
                            if n == 0 {
                                return Err("width value must be positive".to_string());
                            }
                            out.push(u32::try_from(n).map_err(|_| "width overflow".to_string())?);
                        }
                        if out.is_empty() {
                            return Err("widths array cannot be empty".to_string());
                        }
                        out
                    } else if let Some(raw) = opt_str(args, "widths") {
                        parse_u32_list(raw, "widths")?
                    } else {
                        return Err("missing 'widths' (array of positive integers or comma-separated string)".to_string());
                    };
                    let rep = apply_table_widths(&mut pkg, table, &widths, percent)?;
                    let save_rep = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        commit_opts,
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": save_rep.map(|r| r.destination.display().to_string())
                    }))
                }
                "props" => {
                    let table = opt_usize(args, "table").unwrap_or(0);
                    let parse_indices_arg = |field: &str| -> Result<Option<Vec<usize>>, String> {
                        if let Some(arr) = args.get(field).and_then(|v| v.as_array()) {
                            let mut out = Vec::with_capacity(arr.len());
                            for v in arr {
                                let n = v.as_u64().ok_or_else(|| {
                                    format!("{field} array entries must be non-negative integers")
                                })?;
                                out.push(
                                    usize::try_from(n).map_err(|_| format!("{field} overflow"))?,
                                );
                            }
                            Ok(Some(out))
                        } else if let Some(raw) = opt_str(args, field) {
                            Ok(Some(parse_usize_list(raw, field)?))
                        } else {
                            Ok(None)
                        }
                    };
                    let rows = parse_indices_arg("rows")?;
                    let cols = parse_indices_arg("cols")?;
                    let opt_u32_arg = |field: &str| -> Result<Option<u32>, String> {
                        match args.get(field) {
                            None => Ok(None),
                            Some(v) => {
                                let n = v.as_u64().ok_or_else(|| {
                                    format!("{field} must be a non-negative integer")
                                })?;
                                u32::try_from(n)
                                    .map(Some)
                                    .map_err(|_| format!("{field} overflow"))
                            }
                        }
                    };
                    let spec = build_table_props_spec(
                        rows,
                        cols,
                        args.get("tbl_header").and_then(|v| v.as_bool()),
                        args.get("cant_split").and_then(|v| v.as_bool()),
                        opt_str(args, "shading"),
                        opt_str(args, "v_align"),
                        opt_str(args, "h_align"),
                        opt_str(args, "preset"),
                        opt_u32_arg("margin")?,
                        opt_u32_arg("margin_top")?,
                        opt_u32_arg("margin_bottom")?,
                        opt_u32_arg("margin_left")?,
                        opt_u32_arg("margin_right")?,
                        args.get("fit_text").and_then(|v| v.as_bool()),
                    )?;
                    let rep = apply_table_props(&mut pkg, table, &spec)?;
                    let save_rep = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        commit_opts,
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": save_rep.map(|r| r.destination.display().to_string())
                    }))
                }
                "set_formula" => {
                    let table = opt_usize(args, "table").unwrap_or(0);
                    let row = opt_usize(args, "row")
                        .ok_or_else(|| "missing 'row' for set_formula".to_string())?;
                    let col = opt_usize(args, "col")
                        .ok_or_else(|| "missing 'col' for set_formula".to_string())?;
                    let expr = req_str(args, "expr")?;
                    let rep = apply_table_set_formula(&mut pkg, table, row, col, expr)?;
                    let save_rep = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        commit_opts,
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": save_rep.map(|r| r.destination.display().to_string())
                    }))
                }
                "from_csv" => {
                    let (csv_text, csv_path_opt) =
                        match (opt_str(args, "csv"), opt_str(args, "csv_file")) {
                            (Some(_), Some(_)) => {
                                return Err("specify either inline 'csv' or 'csv_file', not both"
                                    .to_string());
                            }
                            (None, None) => {
                                return Err("missing 'csv' or 'csv_file' for from_csv".to_string());
                            }
                            (Some(inline), None) => (inline.to_string(), None),
                            (None, Some(path_str)) => {
                                let p = sandbox.check_read_path(Path::new(path_str))?;
                                let body = read_text_bom_aware(&p, "CSV file")?;
                                (body, Some(p))
                            }
                        };
                    let delimiter =
                        resolve_csv_delimiter(opt_str(args, "delimiter"), csv_path_opt.as_deref())?;
                    let rep = apply_table_from_csv(
                        &mut pkg,
                        &csv_text,
                        opt_str(args, "after"),
                        opt_str(args, "preset"),
                        opt_bool(args, "has_header", false),
                        delimiter,
                    )?;
                    let save_rep = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        commit_opts,
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": save_rep.map(|r| r.destination.display().to_string())
                    }))
                }
                other => Err(format!("unknown table_edit action '{other}'")),
            }
        }
        "wordx_cite_inject" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let track = opt_bool(args, "track", false);
            let author = opt_str(args, "author").unwrap_or(&cfg.author);

            let explicit_db = match opt_str(args, "db") {
                Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                None => None,
            };
            let bib_file = match opt_str(args, "bib") {
                Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                None => None,
            };
            let keys: Vec<String> = args
                .get("keys")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let item_specs_str = args.get("item_specs").and_then(|v| match v {
                Value::String(s) => Some(s.clone()),
                Value::Null => None,
                other => serde_json::to_string(other).ok(),
            });
            let (display_override, eff_loc_label) = resolve_inject_display_and_locator_label(
                opt_str(args, "display"),
                opt_str(args, "label"),
                opt_str(args, "locator"),
                opt_str(args, "locator_label"),
            );
            let (eff_keys, specs) = build_inject_item_specs(
                &keys,
                opt_str(args, "locator"),
                eff_loc_label.as_deref(),
                opt_str(args, "prefix"),
                opt_str(args, "suffix"),
                opt_bool(args, "suppress_author", false)
                    || opt_bool(args, "suppress-author", false),
                item_specs_str.as_deref(),
            )?;
            let mode = match opt_str(args, "mode") {
                Some(m) => parse_citation_mode(m)?,
                None => cfg.citation_mode,
            };

            let bbt_url = opt_str(args, "bbt_url")
                .map(validate_mcp_bbt_url)
                .transpose()?;
            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let library = opt_str(args, "library").or_else(|| opt_str(args, "group"));
            let mut rep = apply_cite_inject_with_bbt_and_library(
                &mut pkg,
                opt_str(args, "part"),
                args.get("note_id").and_then(|v| v.as_u64()),
                opt_usize(args, "table"),
                opt_usize(args, "row"),
                opt_usize(args, "col"),
                opt_str(args, "para"),
                opt_str(args, "anchor"),
                opt_str(args, "after"),
                &eff_keys,
                display_override.as_deref(),
                &specs,
                mode,
                explicit_db.as_deref(),
                cfg.zotero_db_path.as_deref(),
                bib_file.as_deref(),
                opt_bool(args, "bbt", false),
                bbt_url,
                library,
                opt_str(args, "style"),
                opt_bool(args, "superscript", true),
                track,
                author,
            )?;
            let save_rep = mcp_commit_package(
                &mut pkg,
                &input,
                &dest,
                track,
                mcp_commit_opts(args, cfg, dry_run),
                write_hashes,
            )?;
            rep.dry_run = dry_run;
            rep.destination = save_rep.map(|r| r.destination.display().to_string());
            serde_json::to_value(rep).map_err(|e| e.to_string())
        }
        "wordx_cite_unlink" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest = sandbox.check_write_path(Path::new(req_str(args, "output")?))?;
            let dry_run = opt_bool(args, "dry_run", false);
            let kinds_raw = opt_str(args, "kinds").unwrap_or("all");
            let scope = parse_unlink_scope(kinds_raw)?;
            let has_if_match = opt_str(args, "if_match").is_some();

            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let rep = apply_cite_unlink(&mut pkg, scope)?;
            let total_changed =
                rep.fields_unlinked + rep.sdt_unlinked + rep.bookmarks_unlinked + rep.prefs_removed;
            let save_rep = if total_changed > 0 || dest != input || has_if_match {
                mcp_commit_package(
                    &mut pkg,
                    &input,
                    &dest,
                    false,
                    mcp_commit_opts(args, cfg, dry_run),
                    write_hashes,
                )?
            } else {
                *write_hashes = Some(WriteHashes::from_commit(&dest, dry_run, None));
                None
            };
            Ok(json!({
                "fields_unlinked": rep.fields_unlinked,
                "sdt_unlinked": rep.sdt_unlinked,
                "bookmarks_unlinked": rep.bookmarks_unlinked,
                "prefs_removed": rep.prefs_removed,
                "dry_run": dry_run,
                "destination": save_rep.map(|r| r.destination.display().to_string()),
                "kinds": kinds_raw
            }))
        }
        "wordx_figure_edit" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let action = req_str(args, "action")?;
            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;

            let width_cm = args.get("width_cm").and_then(|v| v.as_f64());
            let height_cm = args.get("height_cm").and_then(|v| v.as_f64());

            match action {
                "replace" => {
                    let fig_idx = opt_usize(args, "figure")
                        .ok_or_else(|| "missing 'figure' index for replace".to_string())?;
                    let img = sandbox.check_read_path(Path::new(req_str(args, "image")?))?;
                    let mut rep =
                        apply_figure_replace(&mut pkg, fig_idx, &img, width_cm, height_cm)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    rep.dry_run = dry_run;
                    rep.destination = sr.map(|r| r.destination.display().to_string());
                    serde_json::to_value(rep).map_err(|e| e.to_string())
                }
                "insert" => {
                    let img = sandbox.check_read_path(Path::new(req_str(args, "image")?))?;
                    let mut rep = mcp_apply_figure_insert(&mut pkg, &img, args)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    rep.dry_run = dry_run;
                    rep.destination = sr.map(|r| r.destination.display().to_string());
                    serde_json::to_value(rep).map_err(|e| e.to_string())
                }
                "renumber" => {
                    let track = opt_bool(args, "track", false);
                    let author = opt_str(args, "author").unwrap_or(&cfg.author);
                    let from = opt_usize(args, "from");
                    let delta = args
                        .get("delta")
                        .and_then(|v| v.as_i64())
                        .map(|d| d as isize);
                    let rule = parse_renumber_rule(from, delta, opt_str(args, "map"))?;
                    let cross_docs = collect_sandbox_cross_docs(args, sandbox, dry_run)?;
                    let pre_doc_xml = if cross_docs.is_empty() {
                        String::new()
                    } else {
                        pkg.read_part_string("word/document.xml")
                            .map_err(|e| e.to_string())?
                    };
                    let pairs = if cross_docs.is_empty() {
                        Vec::new()
                    } else {
                        rule_to_old_new_pairs(&rule, &pre_doc_xml)
                    };
                    let rep = apply_figure_renumber(&mut pkg, &rule, track, author)?;
                    let commit_opts = mcp_commit_opts(args, cfg, dry_run);
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        track,
                        commit_opts.clone(),
                        write_hashes,
                    )?;
                    let cross_reports = if cross_docs.is_empty() {
                        Vec::new()
                    } else {
                        apply_cross_docs_renumber(
                            &cross_docs,
                            "figure",
                            &pairs,
                            &CrossDocRenumberOptions {
                                track_changes: track,
                                author: author.to_string(),
                                ..Default::default()
                            },
                            &commit_opts,
                        )?
                    };
                    let mut val = json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    });
                    if !cross_reports.is_empty() {
                        val["cross_docs"] =
                            serde_json::to_value(cross_reports).map_err(|e| e.to_string())?;
                    }
                    Ok(val)
                }
                "sync" => {
                    let track = opt_bool(args, "track", false);
                    let author = opt_str(args, "author").unwrap_or(&cfg.author);
                    let scope = opt_str(args, "scope").unwrap_or("main");
                    let numbering = opt_str(args, "numbering");
                    let chapter = opt_str(args, "chapter");
                    let custom_label =
                        opt_str(args, "label").or_else(|| opt_str(args, "custom_label"));
                    let cross_docs = collect_sandbox_cross_docs(args, sandbox, dry_run)?;
                    let rep = apply_figure_sync(
                        &mut pkg,
                        scope,
                        numbering,
                        chapter,
                        custom_label,
                        track,
                        author,
                    )?;
                    let commit_opts = mcp_commit_opts(args, cfg, dry_run);
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        track,
                        commit_opts.clone(),
                        write_hashes,
                    )?;
                    let cross_reports = if cross_docs.is_empty() {
                        Vec::new()
                    } else {
                        let parsed_scope = FigureScope::parse(scope).map_err(|e| e.to_string())?;
                        let xref_opts = build_xref_opts(numbering, chapter, custom_label)?;
                        apply_cross_docs_renumber(
                            &cross_docs,
                            "figure",
                            &rep.number_mapping,
                            &CrossDocRenumberOptions {
                                figure_scope: Some(parsed_scope),
                                numbering: xref_opts.numbering,
                                chapter: xref_opts.chapter,
                                custom_label: xref_opts.custom_label,
                                track_changes: track,
                                author: author.to_string(),
                                ..Default::default()
                            },
                            &commit_opts,
                        )?
                    };
                    let mut val = json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    });
                    if !cross_reports.is_empty() {
                        val["cross_docs"] =
                            serde_json::to_value(cross_reports).map_err(|e| e.to_string())?;
                    }
                    Ok(val)
                }
                "reorder" => {
                    let track = opt_bool(args, "track", false);
                    let author = opt_str(args, "author").unwrap_or(&cfg.author);
                    let scope = opt_str(args, "scope").unwrap_or("main");
                    let numbering = opt_str(args, "numbering");
                    let chapter = opt_str(args, "chapter");
                    let custom_label =
                        opt_str(args, "label").or_else(|| opt_str(args, "custom_label"));
                    let cross_docs = collect_sandbox_cross_docs(args, sandbox, dry_run)?;
                    let rep = apply_figure_reorder(
                        &mut pkg,
                        scope,
                        opt_str(args, "order"),
                        opt_str(args, "delete"),
                        numbering,
                        chapter,
                        custom_label,
                        track,
                        author,
                    )?;
                    let commit_opts = mcp_commit_opts(args, cfg, dry_run);
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        track,
                        commit_opts.clone(),
                        write_hashes,
                    )?;
                    let cross_reports = if cross_docs.is_empty() {
                        Vec::new()
                    } else {
                        let parsed_scope = FigureScope::parse(scope).map_err(|e| e.to_string())?;
                        let xref_opts = build_xref_opts(numbering, chapter, custom_label)?;
                        apply_cross_docs_renumber(
                            &cross_docs,
                            "figure",
                            &rep.sync.number_mapping,
                            &CrossDocRenumberOptions {
                                deleted_numbers: rep.deleted.clone(),
                                figure_scope: Some(parsed_scope),
                                numbering: xref_opts.numbering,
                                chapter: xref_opts.chapter,
                                custom_label: xref_opts.custom_label,
                                track_changes: track,
                                author: author.to_string(),
                                ..Default::default()
                            },
                            &commit_opts,
                        )?
                    };
                    let mut val = json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    });
                    if !cross_reports.is_empty() {
                        val["cross_docs"] =
                            serde_json::to_value(cross_reports).map_err(|e| e.to_string())?;
                    }
                    Ok(val)
                }
                "link" => {
                    let scope = opt_str(args, "scope").unwrap_or("main");
                    let custom_label =
                        opt_str(args, "label").or_else(|| opt_str(args, "custom_label"));
                    let rep = apply_figure_link(
                        &mut pkg,
                        scope,
                        opt_str(args, "numbering"),
                        custom_label,
                    )?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "props" => {
                    let selector = FigureSelector::from_args(
                        opt_usize(args, "index").or_else(|| opt_usize(args, "figure")),
                        opt_str(args, "rid"),
                        opt_str(args, "caption"),
                    )
                    .map_err(|e| e.to_string())?;
                    let wrap = opt_str(args, "wrap")
                        .map(wordx_review::FigureWrapMode::parse)
                        .transpose()
                        .map_err(|e| e.to_string())?;
                    let h_align = opt_str(args, "align")
                        .or_else(|| opt_str(args, "h_align"))
                        .map(wordx_review::FigureHAlign::parse)
                        .transpose()
                        .map_err(|e| e.to_string())?;
                    let spec = FigurePropsUpdate {
                        descr: opt_str(args, "descr").map(str::to_string),
                        title: opt_str(args, "title").map(str::to_string),
                        width_cm,
                        width_pt: args.get("width_pt").and_then(|v| v.as_f64()),
                        width_in: args.get("width_in").and_then(|v| v.as_f64()),
                        height_cm,
                        scale: args.get("scale").and_then(|v| v.as_f64()),
                        allow_overflow: opt_bool(args, "allow_overflow", false),
                        wrap,
                        h_align,
                    };
                    let rep = apply_figure_props(&mut pkg, &selector, &spec)?;
                    let has_if_match = opt_str(args, "if_match").is_some();
                    let sr = if rep.modified || dest != input || has_if_match {
                        mcp_commit_package(
                            &mut pkg,
                            &input,
                            &dest,
                            false,
                            mcp_commit_opts(args, cfg, dry_run),
                            write_hashes,
                        )?
                    } else {
                        *write_hashes = Some(WriteHashes::from_commit(&dest, dry_run, None));
                        None
                    };
                    let out = FigurePropsCliReport {
                        report: rep,
                        dry_run,
                        destination: sr.map(|r| r.destination.display().to_string()),
                    };
                    serde_json::to_value(out).map_err(|e| e.to_string())
                }
                "fix_overflow" => {
                    let rep = apply_figure_fix_overflow(&mut pkg)?;
                    let has_if_match = opt_str(args, "if_match").is_some();
                    let sr = if rep.modified || dest != input || has_if_match {
                        mcp_commit_package(
                            &mut pkg,
                            &input,
                            &dest,
                            false,
                            mcp_commit_opts(args, cfg, dry_run),
                            write_hashes,
                        )?
                    } else {
                        *write_hashes = Some(WriteHashes::from_commit(&dest, dry_run, None));
                        None
                    };
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                other => Err(format!("unknown figure_edit action '{other}'")),
            }
        }
        "wordx_format_apply" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dry_run = opt_bool(args, "dry_run", false);
            let target = opt_str(args, "target")
                .or_else(|| opt_str(args, "action"))
                .ok_or_else(|| "missing required string argument 'target'".to_string())?;
            let is_replace_font = target == "replace_font"
                || (target == "text" && opt_str(args, "replace_font").is_some());
            let compat_upgrade_mode = if target == "compat" {
                match args.get("upgrade").or_else(|| args.get("mode")) {
                    None | Some(Value::Null) => None,
                    Some(Value::Number(n)) => {
                        let m = n
                            .as_u64()
                            .and_then(|u| u32::try_from(u).ok())
                            .filter(|&v| v > 0)
                            .ok_or_else(|| {
                                "invalid 'upgrade'/'mode' for target='compat' (expected positive integer)"
                                    .to_string()
                            })?;
                        Some(m)
                    }
                    Some(_) => {
                        return Err(
                            "invalid 'upgrade'/'mode' for target='compat' (expected positive integer)"
                                .to_string(),
                        );
                    }
                }
            } else {
                None
            };
            let dest = if (target == "compat" && compat_upgrade_mode.is_none())
                || (dry_run
                    && (matches!(
                        target,
                        "harden_bib_style" | "bib_style" | "clean_unused_fonts" | "compat"
                    ) || is_replace_font))
            {
                sandbox.check_dry_run_output_path(&dest_raw)?
            } else {
                sandbox.check_write_path(&dest_raw)?
            };

            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            if target == "compat" {
                let settings_existed = pkg.has_part("word/settings.xml");
                let settings_xml = if settings_existed {
                    Some(
                        pkg.read_part_string("word/settings.xml")
                            .map_err(|e| e.to_string())?,
                    )
                } else {
                    None
                };
                let Some(target_mode) = compat_upgrade_mode else {
                    let mode_before = settings_xml.as_deref().and_then(parse_compatibility_mode);
                    return Ok(json!({
                        "action": "compat",
                        "mode_before": mode_before,
                        "mode_after": mode_before,
                        "changed": false,
                        "dry_run": false,
                        "destination": Value::Null
                    }));
                };
                let (updated_settings, mode_before, changed) =
                    upgrade_compatibility_mode_in_settings(settings_xml.as_deref(), target_mode)
                        .map_err(|e| e.to_string())?;
                if !dry_run && changed {
                    pkg.set_part_string("word/settings.xml", &updated_settings);
                    if !settings_existed {
                        ensure_settings_part_registered(&mut pkg)?;
                    }
                }
                let commit_opts = mcp_commit_opts(args, cfg, dry_run);
                let has_if_match = commit_opts.expected_sha256.is_some();
                let sr = if (!dry_run && (changed || opt_str(args, "output").is_some()))
                    || (has_if_match && (dry_run || changed || opt_str(args, "output").is_some()))
                {
                    mcp_commit_package(&mut pkg, &input, &dest, false, commit_opts, write_hashes)?
                } else {
                    *write_hashes = Some(WriteHashes::from_commit(&dest, dry_run, None));
                    None
                };
                return Ok(json!({
                    "action": "compat",
                    "mode_before": mode_before,
                    "mode_after": target_mode,
                    "changed": changed,
                    "dry_run": dry_run,
                    "destination": sr.map(|r| r.destination.display().to_string())
                }));
            }
            if is_replace_font {
                let (from, to) = if let Some(spec) = opt_str(args, "replace_font") {
                    parse_replace_font_spec(spec)?
                } else {
                    let from = req_str(args, "from")?;
                    let to = req_str(args, "to")?;
                    if from.trim().is_empty() || to.trim().is_empty() {
                        return Err("both 'from' and 'to' font names must be non-empty".to_string());
                    }
                    (from.to_string(), to.to_string())
                };
                let mut rep = apply_replace_font(&mut pkg, &from, &to, dry_run)?;
                let commit_opts = mcp_commit_opts(args, cfg, dry_run);
                let has_if_match = commit_opts.expected_sha256.is_some();
                let sr = if (!dry_run
                    && (rep.parts_updated > 0 || opt_str(args, "output").is_some()))
                    || (has_if_match
                        && (dry_run || rep.parts_updated > 0 || opt_str(args, "output").is_some()))
                {
                    mcp_commit_package(&mut pkg, &input, &dest, false, commit_opts, write_hashes)?
                } else {
                    *write_hashes = Some(WriteHashes::from_commit(&dest, dry_run, None));
                    None
                };
                rep.destination = sr.map(|r| r.destination.display().to_string());
                return Ok(json!({
                    "action": target,
                    "report": rep,
                    "dry_run": dry_run,
                    "destination": rep.destination
                }));
            }
            if target == "clean_unused_fonts" {
                let rep = apply_clean_unused_fonts(&mut pkg, dry_run)?;
                let changed = !rep.removed_fonts.is_empty() || rep.removed_rels > 0;
                let commit_opts = mcp_commit_opts(args, cfg, dry_run);
                let has_if_match = commit_opts.expected_sha256.is_some();
                let sr = if (!dry_run && (changed || opt_str(args, "output").is_some()))
                    || (has_if_match && (dry_run || changed || opt_str(args, "output").is_some()))
                {
                    mcp_commit_package(&mut pkg, &input, &dest, false, commit_opts, write_hashes)?
                } else {
                    *write_hashes = Some(WriteHashes::from_commit(&dest, dry_run, None));
                    None
                };
                return Ok(json!({
                    "action": "clean_unused_fonts",
                    "removed_fonts": rep.removed_fonts,
                    "kept_fonts": rep.kept_fonts,
                    "removed_rels": rep.removed_rels,
                    "report": rep,
                    "dry_run": dry_run,
                    "destination": sr.map(|r| r.destination.display().to_string())
                }));
            }
            if matches!(target, "harden_bib_style" | "bib_style") {
                let hanging_indent = match args.get("hanging_indent") {
                    Some(Value::Number(n)) => Some(n.to_string()),
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(Value::Null) | None => None,
                    Some(_) => {
                        return Err(
                            "invalid 'hanging_indent' (expected integer twips or length string)"
                                .to_string(),
                        );
                    }
                };
                let size = match args.get("size") {
                    Some(Value::Number(n)) => Some(n.to_string()),
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(Value::Null) | None => None,
                    Some(_) => {
                        return Err(
                            "invalid 'size' (expected font size string like '7.5pt' or '六号')"
                                .to_string(),
                        );
                    }
                };
                let space_before_twips = args
                    .get("space_before_twips")
                    .and_then(|v| v.as_u64())
                    .map(|n| {
                        u32::try_from(n).map_err(|_| "space_before_twips overflow".to_string())
                    })
                    .transpose()?;
                let space_after_twips = args
                    .get("space_after_twips")
                    .and_then(|v| v.as_u64())
                    .map(|n| u32::try_from(n).map_err(|_| "space_after_twips overflow".to_string()))
                    .transpose()?;
                let opts = FormatBibStyleOptions {
                    latin_font: opt_str(args, "latin_font")
                        .or_else(|| opt_str(args, "font"))
                        .map(str::to_string),
                    cjk_font: opt_str(args, "cjk_font")
                        .or_else(|| opt_str(args, "east_asia"))
                        .map(str::to_string),
                    hanging_indent,
                    space_before_twips,
                    space_after_twips,
                    line_spacing: opt_str(args, "line_spacing").map(str::to_string),
                    size,
                    keep_next_bilingual: opt_bool(args, "keep_next_bilingual", false),
                    create_if_missing: args.get("create_if_missing").and_then(|v| v.as_bool()),
                    create_zotero_bibliography: opt_bool(args, "create_zotero_bibliography", false),
                    dry_run,
                };
                let full = apply_format_bib_style_full(&mut pkg, &opts)?;
                let total_changed = full.total_changes();
                let commit_opts = mcp_commit_opts(args, cfg, dry_run);
                let has_if_match = commit_opts.expected_sha256.is_some();
                let sr = if (!dry_run && (total_changed > 0 || opt_str(args, "output").is_some()))
                    || (has_if_match
                        && (dry_run || total_changed > 0 || opt_str(args, "output").is_some()))
                {
                    mcp_commit_package(&mut pkg, &input, &dest, false, commit_opts, write_hashes)?
                } else {
                    *write_hashes = Some(WriteHashes::from_commit(&dest, dry_run, None));
                    None
                };
                let mut obj = json!({
                    "action": target,
                    "styles_updated": full.styles.styles_updated,
                    "styles_created": full.styles.styles_created,
                    "report": full.styles,
                    "dry_run": dry_run,
                    "destination": sr.map(|r| r.destination.display().to_string())
                });
                if let (Some(paras), Value::Object(map)) = (full.paragraphs, &mut obj) {
                    map.insert(
                        "paragraphs".to_string(),
                        serde_json::to_value(paras).map_err(|e| e.to_string())?,
                    );
                }
                return Ok(obj);
            }
            let doc_xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            let styles_xml = pkg.read_part_string("word/styles.xml").ok();
            let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;

            let (updated, rep) = match target {
                "text" => {
                    let scope_query = parse_mcp_scope_query(args)?;
                    let scope = mcp_resolve_format_scope(
                        &doc_xml,
                        styles_xml.as_deref(),
                        &idx,
                        args,
                        &scope_query,
                    )?;
                    let caps = match args.get("caps") {
                        None | Some(Value::Null) => None,
                        Some(Value::Bool(b)) => Some(Some(*b)),
                        Some(Value::String(s)) => Some(parse_tri_bool(s)?),
                        Some(_) => {
                            return Err(
                                "invalid 'caps' (expected boolean or 'true'|'false'|'clear')"
                                    .to_string(),
                            );
                        }
                    };
                    let size_pt = match args.get("size") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(s)) => {
                            Some(parse_font_size_pt(s).map_err(|e| e.to_string())?)
                        }
                        Some(Value::Number(n)) => {
                            Some(parse_font_size_pt(&n.to_string()).map_err(|e| e.to_string())?)
                        }
                        Some(_) => {
                            return Err(
                                "invalid 'size' (expected font size string like '12pt'/'小四' or number)"
                                    .to_string(),
                            );
                        }
                    };
                    let spec = TextFormatSpec {
                        font: opt_str(args, "font").map(str::to_string),
                        east_asia: opt_str(args, "east_asia").map(str::to_string),
                        size_pt,
                        color: opt_str(args, "color")
                            .map(normalize_color)
                            .transpose()
                            .map_err(|e| e.to_string())?,
                        bold: args.get("bold").and_then(|v| v.as_bool()),
                        italic: args.get("italic").and_then(|v| v.as_bool()),
                        caps,
                        underline: opt_str(args, "underline").map(|u| {
                            let low = u.trim().to_ascii_lowercase();
                            if low == "none" || low == "off" {
                                None
                            } else {
                                Some(u.to_string())
                            }
                        }),
                        highlight: opt_str(args, "highlight").map(|h| {
                            let low = h.trim().to_ascii_lowercase();
                            if low == "none" || low == "off" {
                                None
                            } else {
                                Some(h.to_string())
                            }
                        }),
                        clear_char_spacing: opt_bool(args, "clear_char_spacing", false),
                    };
                    let (updated, rep) =
                        format_text(&doc_xml, &idx, &scope, &spec).map_err(|e| e.to_string())?;
                    if opt_bool(args, "sync_numbering", false) && pkg.has_part("word/numbering.xml")
                    {
                        let numbering_xml = pkg
                            .read_part_string("word/numbering.xml")
                            .map_err(|e| e.to_string())?;
                        let target_paras = wordx_review::format::resolve_scope(&idx, &scope)
                            .map_err(|e| e.to_string())?;
                        let (updated_nxml, sync_rep) =
                            wordx_review::numbering::sync_heading_numbering_fonts(
                                &updated,
                                &numbering_xml,
                                styles_xml.as_deref(),
                                &target_paras,
                                opt_str(args, "style"),
                                &spec,
                            )
                            .map_err(|e| e.to_string())?;
                        if sync_rep.levels_updated > 0 {
                            pkg.set_part_string("word/numbering.xml", &updated_nxml);
                        }
                    }
                    (updated, rep)
                }
                "para" => {
                    let scope_query = parse_mcp_scope_query(args)?;
                    let scope = mcp_resolve_format_scope(
                        &doc_xml,
                        styles_xml.as_deref(),
                        &idx,
                        args,
                        &scope_query,
                    )?;
                    let clear_tabs = opt_bool(args, "clear_tabs", false);
                    let outline_lvl = match args
                        .get("outline_lvl")
                        .or_else(|| args.get("outline_level"))
                    {
                        None | Some(Value::Null) => None,
                        Some(Value::Number(n)) => {
                            let v = n
                                .as_u64()
                                .and_then(|u| u8::try_from(u).ok())
                                .filter(|&v| v <= 9)
                                .ok_or_else(|| {
                                    "invalid 'outline_lvl' (expected integer 0..=9)".to_string()
                                })?;
                            Some(Some(v))
                        }
                        Some(Value::String(s)) => Some(parse_outline_level_opt(s)?),
                        Some(_) => {
                            return Err(
                                "invalid 'outline_lvl' (expected 0..=9, 'body', or 'clear')"
                                    .to_string(),
                            );
                        }
                    };
                    let parse_opt_pt_arg = |field: &str| -> Result<Option<f32>, String> {
                        match args.get(field) {
                            None | Some(Value::Null) => Ok(None),
                            Some(Value::Number(n)) => parse_pt_value(&n.to_string())
                                .map(Some)
                                .map_err(|e| e.to_string()),
                            Some(Value::String(s)) => {
                                parse_pt_value(s).map(Some).map_err(|e| e.to_string())
                            }
                            Some(_) => Err(format!(
                                "invalid '{field}' (expected non-negative number or pt string like '0pt')"
                            )),
                        }
                    };
                    let spec = ParaFormatSpec {
                        align: opt_str(args, "align")
                            .map(AlignKind::parse)
                            .transpose()
                            .map_err(|e| e.to_string())?,
                        line_spacing: opt_str(args, "line_spacing")
                            .map(LineSpacingSpec::parse)
                            .transpose()
                            .map_err(|e| e.to_string())?,
                        space_before_pt: parse_opt_pt_arg("space_before")?,
                        space_after_pt: parse_opt_pt_arg("space_after")?,
                        first_line: opt_str(args, "first_line")
                            .map(IndentSpec::parse)
                            .transpose()
                            .map_err(|e| e.to_string())?,
                        hanging: opt_str(args, "hanging")
                            .map(IndentSpec::parse)
                            .transpose()
                            .map_err(|e| e.to_string())?,
                        left_indent: opt_str(args, "left_indent")
                            .map(IndentSpec::parse)
                            .transpose()
                            .map_err(|e| e.to_string())?,
                        right_indent: opt_str(args, "right_indent")
                            .map(IndentSpec::parse)
                            .transpose()
                            .map_err(|e| e.to_string())?,
                        set_style: opt_str(args, "set_style").map(str::to_string),
                        keep_next: args.get("keep_next").and_then(|v| v.as_bool()),
                        keep_lines: args.get("keep_lines").and_then(|v| v.as_bool()),
                        page_break_before: args.get("page_break_before").and_then(|v| v.as_bool()),
                        widow_control: args.get("widow_control").and_then(|v| v.as_bool()),
                        auto_space_cjk: args.get("auto_space_cjk").and_then(|v| v.as_bool()),
                        kinsoku: args.get("kinsoku").and_then(|v| v.as_bool()),
                        overflow_punct: args.get("overflow_punct").and_then(|v| v.as_bool()),
                        bidi: args.get("bidi").and_then(|v| v.as_bool()),
                        suppress_line_numbers: args
                            .get("suppress_line_numbers")
                            .and_then(|v| v.as_bool()),
                        outline_lvl,
                    };
                    format_para_with_clear_tabs(&doc_xml, &idx, &scope, &spec, clear_tabs)
                        .map_err(|e| e.to_string())?
                }
                "page" => {
                    let m = opt_str(args, "margin")
                        .map(parse_length_twips)
                        .transpose()
                        .map_err(|e| e.to_string())?;
                    let ln_size_pt = match args.get("line_number_size") {
                        Some(Value::String(s)) => {
                            Some(parse_font_size_pt(s).map_err(|e| e.to_string())?)
                        }
                        Some(Value::Number(n)) => {
                            let f = n
                                .as_f64()
                                .ok_or_else(|| "invalid 'line_number_size'".to_string())?;
                            if !f.is_finite() || f <= 0.0 {
                                return Err("invalid 'line_number_size' (must be > 0)".to_string());
                            }
                            Some(f as f32)
                        }
                        Some(Value::Null) | None => None,
                        Some(_) => {
                            return Err(
                                "invalid 'line_number_size' (expected number or pt string)"
                                    .to_string(),
                            );
                        }
                    };
                    let ln_spec = LineNumberStyleSpec {
                        font: opt_str(args, "line_number_font")
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string),
                        east_asia: None,
                        size_pt: ln_size_pt,
                        color: opt_str(args, "line_number_color")
                            .map(normalize_color)
                            .transpose()
                            .map_err(|e| e.to_string())?,
                    };
                    let line_number_style = (!ln_spec.is_empty()).then_some(ln_spec);
                    let margin_gutter = match args.get("gutter") {
                        Some(Value::Number(n)) => Some(
                            u32::try_from(n.as_u64().ok_or_else(|| {
                                "invalid 'gutter' (expected non-negative integer twips or length string)"
                                    .to_string()
                            })?)
                            .map_err(|_| "gutter overflow".to_string())?,
                        ),
                        Some(Value::String(s)) => Some(parse_twips_or_length(s)?),
                        Some(Value::Null) | None => None,
                        Some(_) => {
                            return Err(
                                "invalid 'gutter' (expected integer twips or length string)"
                                    .to_string(),
                            );
                        }
                    };
                    let mirror_margins = opt_bool_strict(args, "mirror_margins")?;
                    let even_odd = opt_even_odd(args)?;
                    let spec = PageLayoutSpec {
                        paper: opt_str(args, "paper")
                            .map(PaperKind::parse)
                            .transpose()
                            .map_err(|e| e.to_string())?,
                        orientation: opt_str(args, "orientation")
                            .map(OrientationKind::parse)
                            .transpose()
                            .map_err(|e| e.to_string())?,
                        margin_top: opt_str(args, "margin_top")
                            .map(parse_length_twips)
                            .transpose()
                            .map_err(|e| e.to_string())?
                            .or(m),
                        margin_bottom: opt_str(args, "margin_bottom")
                            .map(parse_length_twips)
                            .transpose()
                            .map_err(|e| e.to_string())?
                            .or(m),
                        margin_left: opt_str(args, "margin_left")
                            .map(parse_length_twips)
                            .transpose()
                            .map_err(|e| e.to_string())?
                            .or(m),
                        margin_right: opt_str(args, "margin_right")
                            .map(parse_length_twips)
                            .transpose()
                            .map_err(|e| e.to_string())?
                            .or(m),
                        margin_gutter,
                        line_numbers: opt_str(args, "line_numbers")
                            .map(LineNumberMode::parse)
                            .transpose()
                            .map_err(|e| e.to_string())?,
                        line_number_style,
                        doc_grid: opt_str(args, "doc_grid")
                            .map(DocGridKind::parse)
                            .transpose()
                            .map_err(|e| e.to_string())?,
                        lines_per_page: args
                            .get("lines_per_page")
                            .and_then(|v| v.as_u64())
                            .map(|n| n.min(u32::MAX as u64) as u32),
                        chars_per_line: args
                            .get("chars_per_line")
                            .and_then(|v| v.as_u64())
                            .map(|n| n.min(u32::MAX as u64) as u32),
                        columns: args
                            .get("columns")
                            .and_then(|v| v.as_u64())
                            .map(|n| n.min(u32::MAX as u64) as u32),
                        col_space_twips: match args.get("col_space") {
                            Some(Value::Number(n)) => {
                                n.as_u64().map(|v| v.min(u32::MAX as u64) as u32)
                            }
                            Some(Value::String(s)) => Some(parse_twips_or_length(s)?),
                            Some(Value::Null) | None => None,
                            Some(_) => {
                                return Err(
                                    "invalid 'col_space' (expected integer twips or length string)"
                                        .to_string(),
                                );
                            }
                        },
                        col_sep: args.get("col_sep").and_then(|v| v.as_bool()),
                    };
                    let section = opt_nonneg_usize_strict(args, "section", "page")?;
                    let rep = apply_format_page_pkg_with_settings(
                        &mut pkg,
                        section,
                        &spec,
                        mirror_margins,
                        even_odd,
                    )?;
                    let settings_xml = pkg.read_part_string("word/settings.xml").ok();
                    let cur_mirror = parse_mirror_margins(settings_xml.as_deref());
                    let cur_even_odd = parse_even_and_odd_headers(settings_xml.as_deref());
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    return Ok(json!({
                        "report": rep,
                        "mirror_margins": cur_mirror,
                        "even_and_odd_headers": cur_even_odd,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }));
                }
                "preset" => {
                    let preset =
                        FormatPreset::parse(req_str(args, "preset")?).map_err(|e| e.to_string())?;
                    format_preset(&doc_xml, preset).map_err(|e| e.to_string())?
                }
                "page_break" => {
                    let after = req_str(args, "after")?;
                    apply_format_page_break(&mut pkg, after)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    return Ok(json!({
                        "action": "page_break",
                        "after": after,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }));
                }
                "break" => {
                    let after = req_str(args, "after")?;
                    let kind = req_str(args, "kind")?;
                    apply_format_break(&mut pkg, after, kind)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    return Ok(json!({
                        "action": "break",
                        "after": after,
                        "kind": kind,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }));
                }
                "landscape" => {
                    let range = req_str(args, "range")?;
                    let (start, end) = apply_format_landscape(&mut pkg, range)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    return Ok(json!({
                        "action": "landscape",
                        "range": format!("p{start}..p{end}"),
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }));
                }
                "page_num" => {
                    let section =
                        opt_nonneg_usize_strict(args, "section", "page_num")?.unwrap_or(0);
                    let fmt = opt_str(args, "format");
                    let restart = args
                        .get("restart")
                        .and_then(|v| v.as_u64())
                        .map(|n| u32::try_from(n).map_err(|_| "restart overflow".to_string()))
                        .transpose()?;
                    let title_pg = opt_bool_strict(args, "title_pg")?;
                    let even_odd = opt_even_odd(args)?;
                    apply_format_page_num_with_opts(
                        &mut pkg, section, fmt, restart, title_pg, even_odd,
                    )?;
                    let settings_xml = pkg.read_part_string("word/settings.xml").ok();
                    let cur_even_odd = parse_even_and_odd_headers(settings_xml.as_deref());
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    return Ok(json!({
                        "action": "page_num",
                        "section": section,
                        "even_and_odd_headers": cur_even_odd,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }));
                }
                "style_set" => {
                    let style_id = opt_str(args, "style_id")
                        .or_else(|| opt_str(args, "style"))
                        .ok_or_else(|| "missing 'style_id' for style_set".to_string())?;
                    let style_size = match args.get("size") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(s)) => Some(s.clone()),
                        Some(Value::Number(n)) => Some(n.to_string()),
                        Some(_) => {
                            return Err(
                                "invalid 'size' (expected font size string like '12pt'/'小四' or number)"
                                    .to_string(),
                            );
                        }
                    };
                    let rep = apply_format_style_set_with_opts(
                        &mut pkg,
                        style_id,
                        opt_str(args, "range"),
                        opt_str(args, "font"),
                        opt_str(args, "east_asia"),
                        style_size.as_deref(),
                        args.get("bold").and_then(|v| v.as_bool()),
                        args.get("italic").and_then(|v| v.as_bool()),
                        opt_str(args, "color"),
                        opt_str(args, "align"),
                        opt_bool(args, "sync_numbering", false),
                    )?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    return Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }));
                }
                "clear" => {
                    let scope_query = parse_mcp_scope_query(args)?;
                    let scope = mcp_resolve_format_scope(
                        &doc_xml,
                        styles_xml.as_deref(),
                        &idx,
                        args,
                        &scope_query,
                    )?;
                    let indices = wordx_review::format::resolve_scope(&idx, &scope)
                        .map_err(|e| e.to_string())?;
                    let mut updated_doc = doc_xml.clone();
                    let mut cleared = 0usize;
                    let mut run_idx = 0usize;
                    while run_idx < indices.len() {
                        let start = indices[run_idx];
                        let mut end = start + 1;
                        while run_idx + 1 < indices.len() && indices[run_idx + 1] == end {
                            run_idx += 1;
                            end += 1;
                        }
                        updated_doc = clear_direct_formatting(&updated_doc, start, end)
                            .map_err(|e| e.to_string())?;
                        cleared += end - start;
                        run_idx += 1;
                    }
                    pkg.set_part_string("word/document.xml", &updated_doc);
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    return Ok(json!({
                        "action": "clear",
                        "paragraphs_cleared": cleared,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }));
                }
                "toc" => {
                    let kind = opt_str(args, "kind").unwrap_or("toc");
                    let toc_opts = FormatTocOptions {
                        levels: opt_str(args, "levels").map(str::to_string),
                        label: opt_str(args, "label").map(str::to_string),
                        populate: opt_bool(args, "populate", true),
                        wrap_sdt: opt_bool(args, "wrap_sdt", false),
                        harden_styles: opt_bool(args, "harden_styles", false),
                        update_fields_on_open: opt_bool(args, "update_fields_on_open", false),
                    };
                    let rep = apply_format_toc_with_opts(
                        &mut pkg,
                        kind,
                        opt_str(args, "after"),
                        opt_str(args, "title"),
                        &toc_opts,
                    )?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    return Ok(json!({
                        "action": "toc",
                        "kind": format!("{:?}", rep.kind),
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }));
                }
                "toc_styles" => {
                    let latin_font = opt_str(args, "latin_font").or_else(|| opt_str(args, "font"));
                    let cjk_font = opt_str(args, "cjk_font").or_else(|| opt_str(args, "east_asia"));
                    let levels = opt_str(args, "levels");
                    let rep =
                        apply_format_toc_styles(&mut pkg, latin_font, cjk_font, levels, dry_run)?;
                    let styles_updated = rep.updated_styles.len() + rep.created_styles.len();
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    return Ok(json!({
                        "action": "toc_styles",
                        "styles_updated": styles_updated,
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }));
                }
                "clean_outline" => {
                    let rep = apply_format_clean_outline(&mut pkg, dry_run)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    return Ok(json!({
                        "action": "clean_outline",
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }));
                }
                "math" => {
                    let font = opt_str(args, "font")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Cambria Math");
                    let fix_minus = opt_bool(args, "fix_minus", false);
                    let normalize_sty = opt_bool(args, "normalize_sty", true);
                    let only_minus = opt_bool(args, "only_minus", false);
                    let upright_tokens = parse_str_list_arg(args, "upright_tokens");
                    let scope_query = parse_mcp_scope_query(args)?;
                    let scope = if !opt_bool(args, "all", false)
                        && opt_str(args, "range").is_none()
                        && opt_str(args, "anchor").is_none()
                        && scope_query.is_empty()
                    {
                        None
                    } else {
                        Some(mcp_resolve_format_scope(
                            &doc_xml,
                            styles_xml.as_deref(),
                            &idx,
                            args,
                            &scope_query,
                        )?)
                    };
                    let opts = MathFormatOptions {
                        font: font.to_string(),
                        fix_minus,
                        normalize_sty,
                        only_minus,
                        upright_tokens,
                    };
                    let (updated_math, rep) = format_math_in_scope(
                        &doc_xml,
                        styles_xml.as_deref(),
                        scope.as_ref(),
                        &opts,
                    )
                    .map_err(|e| e.to_string())?;
                    pkg.set_part_string("word/document.xml", &updated_math);
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    return Ok(json!({
                        "action": "math",
                        "patched_paras": rep.patched_paras,
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }));
                }
                "watermark" => {
                    let text = opt_str(args, "text");
                    let color = opt_str(args, "color").unwrap_or("C0C0C0");
                    let angle = args
                        .get("angle")
                        .and_then(|v| v.as_i64())
                        .and_then(|n| i32::try_from(n).ok())
                        .unwrap_or(-45);
                    let font = opt_str(args, "font").unwrap_or("Times New Roman");
                    let size_pt = opt_str(args, "size")
                        .and_then(|s| s.trim().trim_end_matches("pt").parse::<u16>().ok())
                        .or_else(|| {
                            args.get("size")
                                .and_then(|v| v.as_u64())
                                .and_then(|n| u16::try_from(n).ok())
                        })
                        .unwrap_or(0);
                    let clear = opt_bool(args, "clear", false);
                    let section = opt_nonneg_usize_strict(args, "section", "watermark")?;
                    let rep = apply_format_watermark(
                        &mut pkg, text, color, angle, font, size_pt, clear, section,
                    )?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    return Ok(json!({
                        "action": "watermark",
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }));
                }
                "page_border" => {
                    let style = opt_str(args, "style").unwrap_or("single");
                    let color = opt_str(args, "color").unwrap_or("000000");
                    let sz = args
                        .get("sz")
                        .and_then(|v| v.as_u64())
                        .and_then(|n| u32::try_from(n).ok())
                        .unwrap_or(12);
                    let space = args
                        .get("space")
                        .and_then(|v| v.as_u64())
                        .and_then(|n| u32::try_from(n).ok())
                        .unwrap_or(24);
                    let offset_from = opt_str(args, "offset_from");
                    let clear = opt_bool(args, "clear", false);
                    let section = opt_nonneg_usize_strict(args, "section", "page_border")?;
                    let rep = apply_format_page_border(
                        &mut pkg,
                        style,
                        color,
                        sz,
                        space,
                        offset_from,
                        clear,
                        section,
                    )?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    return Ok(json!({
                        "action": "page_border",
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }));
                }
                other => return Err(format!("unknown format_apply target '{other}'")),
            };

            pkg.set_part_string("word/document.xml", &updated);
            let sr = mcp_commit_package(
                &mut pkg,
                &input,
                &dest,
                false,
                mcp_commit_opts(args, cfg, dry_run),
                write_hashes,
            )?;
            Ok(json!({
                "report": rep,
                "dry_run": dry_run,
                "destination": sr.map(|r| r.destination.display().to_string())
            }))
        }
        "wordx_review_accept_all" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let strip_comments = opt_bool(args, "strip_comments", false);
            let part = opt_str(args, "part");
            let action = opt_str(args, "action").unwrap_or("accept");

            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            match action {
                "accept" => {
                    let rep = apply_review_accept_all_with_part(&mut pkg, strip_comments, part)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "action": "accept",
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "reject" => {
                    let rep =
                        apply_review_reject_with_part(&mut pkg, Vec::new(), None, true, part)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "action": "reject",
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                other => Err(format!(
                    "unknown wordx_review_accept_all action '{other}' (expected accept|reject)"
                )),
            }
        }
        "wordx_comments_add" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let author = opt_str(args, "author").unwrap_or(&cfg.author);

            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let res = apply_comments_add_with_range(
                &mut pkg,
                opt_str(args, "para"),
                opt_str(args, "end_para"),
                opt_str(args, "anchor"),
                opt_str(args, "target_text"),
                req_str(args, "text")?,
                author,
                opt_str(args, "initials"),
                opt_str(args, "reply_to"),
            )?;
            let sr = mcp_commit_package(
                &mut pkg,
                &input,
                &dest,
                false,
                mcp_commit_opts(args, cfg, dry_run),
                write_hashes,
            )?;
            Ok(json!({
                "comment_id": res.comment_id,
                "para_idx": res.para_idx,
                "para_id_hex": res.para_id_hex,
                "anchored_text": res.anchored_text,
                "dry_run": dry_run,
                "destination": sr.map(|r| r.destination.display().to_string())
            }))
        }
        "wordx_xref_sync" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let action = opt_str(args, "action").unwrap_or("sync");
            match action {
                "list" => {
                    let pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let doc_xml = pkg
                        .read_part_string("word/document.xml")
                        .map_err(|e| e.to_string())?;
                    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
                    let entries = list_xrefs(&idx);
                    serde_json::to_value(entries).map_err(|e| e.to_string())
                }
                "sync" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let update_fields_on_open = opt_bool(args, "update_fields_on_open", false);
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let (rep, toc_rep) =
                        apply_xref_sync_with_opts(&mut pkg, update_fields_on_open)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "toc_report": toc_rep,
                        "update_fields_enabled": update_fields_on_open,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                other => Err(format!(
                    "unknown wordx_xref_sync action '{other}' (expected list|sync)"
                )),
            }
        }
        "wordx_batch" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let ops_val = args
                .get("ops")
                .cloned()
                .ok_or_else(|| "missing array argument 'ops'".to_string())?;
            let mut ops: Vec<BatchOp> = serde_json::from_value(ops_val)
                .map_err(|e| format!("invalid 'ops' batch array: {e}"))?;

            // Validate nested read paths inside batch ops against the MCP sandbox.
            for op in &mut ops {
                match op {
                    BatchOp::CiteInject { db, bib, .. } | BatchOp::CiteEdit { db, bib, .. } => {
                        if let Some(p) = db {
                            *p = sandbox.check_read_path(p)?;
                        }
                        if let Some(p) = bib {
                            *p = sandbox.check_read_path(p)?;
                        }
                    }
                    BatchOp::FigureReplace { image, .. } | BatchOp::FigureInsert { image, .. } => {
                        *image = sandbox.check_read_path(image)?;
                    }
                    BatchOp::Split { out_dir, .. } => {
                        *out_dir = sandbox.check_write_path(out_dir)?;
                    }
                    BatchOp::AppendMd { md_file, .. } => {
                        if let Some(p) = md_file {
                            *p = sandbox.check_read_path(p)?;
                        }
                    }
                    _ => {}
                }
            }

            let script = BatchScript {
                track_changes: args.get("track_changes").and_then(|v| v.as_bool()),
                author: opt_str(args, "author").map(str::to_string),
                ops,
            };
            let summary = execute_batch_script(
                &input,
                Some(&dest),
                script,
                None,
                &cfg.author,
                cfg.zotero_db_path.as_deref(),
                mcp_commit_opts(args, cfg, dry_run),
            )?;
            serde_json::to_value(summary).map_err(|e| e.to_string())
        }
        "wordx_eq_xref" => {
            let action = req_str(args, "action")?;
            let dry_run = opt_bool(args, "dry_run", false);
            let commit_opts = mcp_commit_opts(args, cfg, dry_run);
            if action == "sync_frontmatter" {
                let src_raw = opt_str(args, "source")
                    .or_else(|| opt_str(args, "file"))
                    .ok_or_else(|| "missing required 'source' (or 'file') parameter".to_string())?;
                let source = sandbox.check_read_path(Path::new(src_raw))?;
                let check_only = opt_bool(args, "check_only", false);
                let mut target_paths = Vec::new();
                if let Some(arr) = args.get("targets").and_then(Value::as_array) {
                    for entry in arr {
                        let raw = entry.as_str().ok_or_else(|| {
                            "targets array entries must be path strings".to_string()
                        })?;
                        let checked = if check_only || dry_run {
                            sandbox.check_read_path(Path::new(raw))?
                        } else {
                            let r = sandbox.check_read_path(Path::new(raw))?;
                            sandbox.check_write_path(&r)?
                        };
                        target_paths.push(checked);
                    }
                } else if let Some(single) = opt_str(args, "target") {
                    let checked = if check_only || dry_run {
                        sandbox.check_read_path(Path::new(single))?
                    } else {
                        let r = sandbox.check_read_path(Path::new(single))?;
                        sandbox.check_write_path(&r)?
                    };
                    target_paths.push(checked);
                }
                let rep = apply_sync_frontmatter(
                    &source,
                    &target_paths,
                    opt_usize(args, "paragraphs"),
                    check_only,
                    commit_opts,
                )?;
                if rep.targets.len() == 1 {
                    *write_hashes = Some(WriteHashes {
                        sha256_before: rep.targets[0].sha256_before.clone(),
                        sha256_after: rep.targets[0].sha256_after.clone(),
                    });
                } else {
                    *write_hashes = Some(WriteHashes {
                        sha256_before: None,
                        sha256_after: None,
                    });
                }
                return serde_json::to_value(rep).map_err(|e| e.to_string());
            }

            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;

            match action {
                "sync" => {
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let track = opt_bool(args, "track", false);
                    let author = opt_str(args, "author").unwrap_or(&cfg.author);
                    let rep = apply_eq_sync(&mut pkg, opt_str(args, "numbering"), track, author)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        track,
                        commit_opts,
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "link" => {
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let rep = apply_eq_link(&mut pkg, opt_str(args, "numbering"))?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        commit_opts,
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "insert_numbered" => mcp_math_insert_numbered(args, sandbox, cfg, write_hashes),
                "sync_fields" => {
                    let port = match args.get("zotero_port").and_then(Value::as_u64) {
                        Some(n) => {
                            let p = u16::try_from(n)
                                .ok()
                                .filter(|&v| v > 0)
                                .ok_or_else(|| format!("invalid Zotero Connector port '{n}'"))?;
                            Some(p)
                        }
                        None => None,
                    };
                    let sync_opts = SyncFieldsOptions {
                        offline_cite_preview: opt_bool(args, "offline_cite_preview", false),
                        cite_style: opt_str(args, "cite_style").map(ToString::to_string),
                        word_refresh: opt_bool(args, "word_refresh", false),
                        zotero_refresh: opt_bool(args, "zotero_refresh", false),
                        zotero_port: port,
                        update_fields_on_open: opt_bool(args, "update_fields_on_open", false),
                    };
                    let pre_sha = if dest.exists() {
                        sha256_file_hex(&dest).ok()
                    } else {
                        None
                    };
                    let rep = apply_sync_fields_full(&input, &dest, &sync_opts, commit_opts)?;
                    let post_sha = if dry_run {
                        None
                    } else if dest.exists() {
                        sha256_file_hex(&dest).ok()
                    } else {
                        pre_sha.clone()
                    };
                    *write_hashes = Some(WriteHashes {
                        sha256_before: pre_sha,
                        sha256_after: post_sha,
                    });
                    serde_json::to_value(rep).map_err(|e| e.to_string())
                }
                other => Err(format!(
                    "unknown eq_xref action '{other}' (expected sync|link|insert_numbered|sync_fields|sync_frontmatter)"
                )),
            }
        }
        "wordx_review_list" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let pkg = DocxPackage::open(&file).map_err(|e| e.to_string())?;
            let author = opt_str(args, "author");
            let part = opt_str(args, "part");
            if opt_bool(args, "summary", false) {
                let fmt = opt_str(args, "format")
                    .map(|s| s.trim().to_ascii_lowercase())
                    .unwrap_or_else(|| "json".to_string());
                if !matches!(fmt.as_str(), "md" | "markdown" | "json") {
                    return Err(format!(
                        "unknown review summary format '{fmt}' (expected md|json)"
                    ));
                }
                let rep = match part {
                    Some(p) => apply_review_summary_with_part(&pkg, author, Some(p))?,
                    None => apply_review_summary(&pkg, author)?,
                };
                let mut val = serde_json::to_value(&rep).map_err(|e| e.to_string())?;
                if fmt == "md" || fmt == "markdown" {
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert("format".to_string(), json!("md"));
                        obj.insert(
                            "markdown".to_string(),
                            json!(format_revision_summary_markdown(&rep)),
                        );
                    }
                }
                Ok(val)
            } else {
                let scope = parse_mcp_scope_query(args)?;
                let range = opt_str(args, "range");
                let (offset, limit, max_bytes) = parse_pagination_args(args);
                let mut items = apply_review_list_with_part(&pkg, part)?;
                if let Some(a) = author.map(str::trim).filter(|s| !s.is_empty()) {
                    items.retain(|i| i.author.trim().eq_ignore_ascii_case(a));
                }
                if !scope.is_empty() || range.is_some() {
                    let target_part = resolve_part_path(part);
                    let part_xml = pkg
                        .read_part_string(&target_part)
                        .map_err(|e| e.to_string())?;
                    let styles_xml = if pkg.has_part("word/styles.xml") {
                        pkg.read_part_string("word/styles.xml").ok()
                    } else {
                        None
                    };
                    let idx = DocumentIndex::parse(&part_xml).map_err(|e| e.to_string())?;
                    let mut allowed_vec = scope
                        .resolve(&part_xml, styles_xml.as_deref(), &idx)
                        .map_err(|e| e.to_string())?;
                    if let Some(r) = range {
                        let (rs, re_excl) = parse_range(Some(r), idx.paragraphs.len())?;
                        allowed_vec.retain(|&i| i >= rs && i < re_excl);
                    }
                    let allowed: BTreeSet<usize> = allowed_vec.into_iter().collect();
                    items.retain(|i| {
                        i.part.as_deref().unwrap_or("word/document.xml") == target_part
                            && i.para_idx.is_some_and(|p| allowed.contains(&p))
                    });
                }
                let paged = paginate_items(items, offset, limit, max_bytes);
                serde_json::to_value(paged).map_err(|e| e.to_string())
            }
        }
        "wordx_review_accept" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let action = opt_str(args, "action").unwrap_or("accept");
            let dry_run = opt_bool(args, "dry_run", false);
            let part = opt_str(args, "part");
            match action {
                "accept" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let ids: Vec<String> = args
                        .get("ids")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    let author = opt_str(args, "author").map(str::to_string);
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let rep = apply_review_accept_with_part(&mut pkg, ids, author, part)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "export_clean" => {
                    let out_raw = opt_str(args, "output").ok_or_else(|| {
                        "missing 'output' for wordx_review_accept action='export_clean' (source file cannot be overwritten)".to_string()
                    })?;
                    let dest = sandbox.check_write_path(Path::new(out_raw))?;
                    let opts = ExportCleanOptions {
                        strip_hidden: opt_bool(args, "strip_hidden", true),
                        strip_comments: opt_bool(args, "strip_comments", true),
                        normalize_review_colors: opt_bool(args, "normalize_review_colors", false),
                        dry_run,
                        expected_sha256: opt_str(args, "if_match").map(str::to_string),
                    };
                    let pre_sha = if dest.exists() {
                        sha256_file_hex(&dest).ok()
                    } else {
                        None
                    };
                    let rep = apply_review_export_clean(&input, &dest, &opts)?;
                    let post_sha = if dry_run {
                        None
                    } else if dest.exists() {
                        sha256_file_hex(&dest).ok()
                    } else {
                        pre_sha.clone()
                    };
                    *write_hashes = Some(WriteHashes {
                        sha256_before: pre_sha,
                        sha256_after: post_sha,
                    });
                    let destination = (!dry_run).then(|| rep.output.clone());
                    Ok(json!({
                        "action": "export_clean",
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": destination
                    }))
                }
                other => Err(format!(
                    "unknown wordx_review_accept action '{other}' (expected accept|export_clean)"
                )),
            }
        }
        "wordx_review_reject" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let all = opt_bool(args, "all", false);
            let ids: Vec<String> = args
                .get("ids")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let author = opt_str(args, "author").map(str::to_string);
            let part = opt_str(args, "part");
            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let rep = apply_review_reject_with_part(&mut pkg, ids, author, all, part)?;
            let sr = mcp_commit_package(
                &mut pkg,
                &input,
                &dest,
                false,
                mcp_commit_opts(args, cfg, dry_run),
                write_hashes,
            )?;
            Ok(json!({
                "report": rep,
                "dry_run": dry_run,
                "destination": sr.map(|r| r.destination.display().to_string())
            }))
        }
        "wordx_diff" => {
            let old_raw = opt_str(args, "old_file")
                .or_else(|| opt_str(args, "file"))
                .ok_or_else(|| "missing required string argument 'old_file'".to_string())?;
            let old_file = sandbox.check_read_path(Path::new(old_raw))?;
            let new_file = sandbox.check_read_path(Path::new(req_str(args, "new_file")?))?;
            let dest = sandbox.check_write_path(Path::new(req_str(args, "output")?))?;
            let dry_run = opt_bool(args, "dry_run", false);
            let author = opt_str(args, "author").unwrap_or(&cfg.author);

            let mut pkg = DocxPackage::open(&old_file).map_err(|e| e.to_string())?;
            let rep = apply_diff(&mut pkg, &new_file, author, None)?;
            let has_changes = rep.insertions > 0 || rep.deletions > 0;
            let sr = mcp_commit_package(
                &mut pkg,
                &old_file,
                &dest,
                has_changes,
                mcp_commit_opts(args, cfg, dry_run),
                write_hashes,
            )?;
            Ok(json!({
                "report": rep,
                "dry_run": dry_run,
                "destination": sr.map(|r| r.destination.display().to_string())
            }))
        }
        "wordx_merge" => {
            let action = opt_str(args, "action");
            if action == Some("merge_feedback")
                || (action.is_none() && (args.get("into").is_some() || args.get("from").is_some()))
            {
                let base = sandbox.check_read_path(Path::new(req_str(args, "base")?))?;
                let into = sandbox.check_read_path(Path::new(req_str(args, "into")?))?;
                let from = sandbox.check_read_path(Path::new(req_str(args, "from")?))?;
                let dest = sandbox.check_write_path(Path::new(req_str(args, "output")?))?;
                let comments_only = opt_bool(args, "comments_only", false);
                let dry_run = opt_bool(args, "dry_run", false);
                let pre_sha = if dest.exists() {
                    sha256_file_hex(&dest).ok()
                } else {
                    None
                };
                let rep = apply_review_merge_feedback(
                    &base,
                    &into,
                    &from,
                    &dest,
                    comments_only,
                    mcp_commit_opts(args, cfg, dry_run),
                )?;
                let post_sha = if dry_run {
                    None
                } else if dest.exists() {
                    sha256_file_hex(&dest).ok()
                } else {
                    pre_sha.clone()
                };
                *write_hashes = Some(WriteHashes {
                    sha256_before: pre_sha,
                    sha256_after: post_sha,
                });
                return serde_json::to_value(rep).map_err(|e| e.to_string());
            }

            let is_split = action == Some("split")
                || (args.get("parts").is_none()
                    && (args.get("out_dir").is_some()
                        || args.get("split_by").is_some()
                        || args.get("ranges").is_some()));
            if is_split {
                let src_raw = opt_str(args, "file")
                    .or_else(|| opt_str(args, "base"))
                    .ok_or_else(|| {
                        "missing required string argument 'file' (for split mode)".to_string()
                    })?;
                let input = sandbox.check_read_path(Path::new(src_raw))?;
                let out_dir = sandbox.check_write_path(Path::new(req_str(args, "out_dir")?))?;
                let split_by = opt_str(args, "split_by").or_else(|| opt_str(args, "by"));
                let ranges = opt_str(args, "ranges");
                let prefix = opt_str(args, "prefix");
                let force = opt_bool(args, "force", false);
                let dry_run = opt_bool(args, "dry_run", false);
                let if_match = opt_str(args, "if_match");
                let pre_sha = sha256_file_hex(&input).ok();
                let pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                let rep = apply_split_and_write(
                    &input, &pkg, &out_dir, split_by, ranges, prefix, force, dry_run, if_match,
                )?;
                *write_hashes = Some(WriteHashes {
                    sha256_before: pre_sha.clone(),
                    sha256_after: if dry_run { None } else { pre_sha },
                });
                return serde_json::to_value(rep).map_err(|e| e.to_string());
            }

            let base = sandbox.check_read_path(Path::new(req_str(args, "base")?))?;
            let parts_arr = args
                .get("parts")
                .and_then(|v| v.as_array())
                .ok_or_else(|| "missing required array argument 'parts'".to_string())?;
            if parts_arr.is_empty() {
                return Err("argument 'parts' must contain at least one path".to_string());
            }
            let mut checked_parts = Vec::with_capacity(parts_arr.len());
            for item in parts_arr {
                let p = item
                    .as_str()
                    .ok_or_else(|| "every entry in 'parts' must be a string path".to_string())?;
                checked_parts.push(sandbox.check_read_path(Path::new(p))?);
            }
            let dest = sandbox.check_write_path(Path::new(req_str(args, "output")?))?;
            let break_raw = opt_str(args, "break")
                .or_else(|| opt_str(args, "break_kind"))
                .unwrap_or("page");
            let preserve_styles = opt_bool(args, "preserve_styles", false);
            let force = opt_bool(args, "force", false);
            let dry_run = opt_bool(args, "dry_run", false);

            if !dry_run && dest.exists() && !force {
                return Err(format!(
                    "destination '{}' already exists (pass force=true to overwrite)",
                    dest.display()
                ));
            }

            let mut base_pkg = DocxPackage::open(&base).map_err(|e| e.to_string())?;
            let rep = apply_merge(&mut base_pkg, &checked_parts, break_raw, preserve_styles)?;
            let sr = mcp_commit_package(
                &mut base_pkg,
                &base,
                &dest,
                false,
                mcp_commit_opts(args, cfg, dry_run),
                write_hashes,
            )?;
            Ok(json!({
                "report": rep,
                "dry_run": dry_run,
                "destination": sr.map(|r| r.destination.display().to_string())
            }))
        }
        "wordx_footnote" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let action = req_str(args, "action")?;
            let endnote = opt_bool(args, "endnote", false);
            match action {
                "list" => {
                    let kind = if endnote {
                        NoteKind::Endnote
                    } else {
                        NoteKind::Footnote
                    };
                    let cached = doc_cache.get_or_load(&input)?;
                    let items = if cached.pkg.has_part(kind.part_path()) {
                        let notes_xml = cached
                            .pkg
                            .read_part_string(kind.part_path())
                            .map_err(|e| e.to_string())?;
                        list_notes(&notes_xml, &cached.doc_xml, kind).map_err(|e| e.to_string())?
                    } else {
                        Vec::new()
                    };
                    serde_json::to_value(items).map_err(|e| e.to_string())
                }
                "add" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let res = apply_footnote_add(
                        &mut pkg,
                        opt_str(args, "para"),
                        opt_str(args, "anchor"),
                        opt_str(args, "after"),
                        req_str(args, "text")?,
                        endnote,
                    )?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "id": res.id,
                        "kind": res.kind,
                        "para_idx": res.para_idx,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "delete" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let id = args
                        .get("id")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| "missing integer 'id' for footnote delete".to_string())?;
                    let allow_citation_delete = opt_bool(args, "allow_citation_delete", false);
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    apply_footnote_delete_with_opts(&mut pkg, id, endnote, allow_citation_delete)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "id": id,
                        "endnote": endnote,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "convert" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let id = args.get("id").and_then(|v| v.as_u64());
                    let all = opt_bool(args, "all", false);
                    let to = req_str(args, "to")?;
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let res = apply_footnote_convert(&mut pkg, id, all, to)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "from_kind": res.from_kind,
                        "to_kind": res.to_kind,
                        "converted": res.converted,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "props" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let kind = opt_str(args, "kind").unwrap_or("footnote");
                    let section = opt_usize(args, "section");
                    let restart = opt_str(args, "restart");
                    let num_fmt = opt_str(args, "num_fmt");
                    let num_start = match args.get("num_start") {
                        None => None,
                        Some(v) => {
                            let n = v.as_u64().ok_or_else(|| {
                                "num_start must be a positive integer".to_string()
                            })?;
                            Some(u32::try_from(n).map_err(|_| "num_start overflow".to_string())?)
                        }
                    };
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let res =
                        apply_footnote_props(&mut pkg, kind, section, restart, num_fmt, num_start)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "kind": res.kind,
                        "section_idx": res.section_idx,
                        "target": res.target,
                        "restart": res.restart,
                        "num_fmt": res.num_fmt,
                        "num_start": res.num_start,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                other => Err(format!(
                    "unknown wordx_footnote action '{other}' (expected list|add|delete|convert|props)"
                )),
            }
        }
        "wordx_comments_resolve" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let comment_id = req_str(args, "id")?;
            let reopen = opt_bool(args, "reopen", false);
            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let changed = apply_comments_resolve(&mut pkg, comment_id, !reopen)?;
            let sr = mcp_commit_package(
                &mut pkg,
                &input,
                &dest,
                false,
                mcp_commit_opts(args, cfg, dry_run),
                write_hashes,
            )?;
            Ok(json!({
                "comment_id": comment_id,
                "done": !reopen,
                "changed": changed,
                "dry_run": dry_run,
                "destination": sr.map(|r| r.destination.display().to_string())
            }))
        }
        "wordx_comments_delete" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let comment_id = req_str(args, "id")?;
            let cascade = opt_bool(args, "cascade", false);
            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let res = apply_comments_delete(&mut pkg, comment_id, cascade)?;
            let sr = mcp_commit_package(
                &mut pkg,
                &input,
                &dest,
                false,
                mcp_commit_opts(args, cfg, dry_run),
                write_hashes,
            )?;
            Ok(json!({
                "deleted_ids": res.deleted_ids,
                "reparented_ids": res.reparented_ids,
                "removed_doc_markers": res.removed_doc_markers,
                "dry_run": dry_run,
                "destination": sr.map(|r| r.destination.display().to_string())
            }))
        }
        "wordx_sanitize" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let inspect_only = opt_bool(args, "inspect_only", false);
            if inspect_only {
                let pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                let rep = inspect_package_security_and_metadata(&pkg)?;
                return serde_json::to_value(rep).map_err(|e| e.to_string());
            }
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let strip_metadata = match args.get("strip_metadata") {
                None | Some(Value::Null) => None,
                Some(Value::Bool(b)) => Some(*b),
                Some(_) => {
                    return Err("invalid 'strip_metadata' (expected boolean)".to_string());
                }
            };
            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let rep = apply_sanitize_with_options(
                &mut pkg,
                SanitizeOptions {
                    anonymize_authors: opt_str(args, "anonymize_authors"),
                    strip_rsids: opt_bool(args, "strip_rsids", false),
                    prune_unused_media: opt_bool(args, "prune_unused_media", false),
                    fix_docpr_ids: opt_bool(args, "fix_docpr_ids", false),
                    security: SanitizeSecurityOptions {
                        strip_macros: opt_bool(args, "strip_macros", false),
                        strip_external_templates: opt_bool(args, "strip_external_templates", false),
                        strip_tracking_links: opt_bool(args, "strip_tracking_links", false),
                        strip_hidden_text: opt_bool(args, "strip_hidden_text", false),
                        clear_update_fields: opt_bool(args, "clear_update_fields", false),
                    },
                    strip_metadata,
                },
            )?;
            let sr = mcp_commit_package(
                &mut pkg,
                &input,
                &dest,
                false,
                mcp_commit_opts(args, cfg, dry_run),
                write_hashes,
            )?;
            Ok(json!({
                "report": rep,
                "dry_run": dry_run,
                "destination": sr.map(|r| r.destination.display().to_string())
            }))
        }
        "wordx_link" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let action = req_str(args, "action")?;
            match action {
                "list" => {
                    let cached = doc_cache.get_or_load(&input)?;
                    let part_path = resolve_part_path(opt_str(args, "part"));
                    let rels_path = rels_part_for_source(&part_path);
                    let part_xml_owned;
                    let part_xml = if part_path == "word/document.xml" {
                        cached.doc_xml.as_str()
                    } else {
                        part_xml_owned = cached
                            .pkg
                            .read_part_string(&part_path)
                            .map_err(|e| e.to_string())?;
                        part_xml_owned.as_str()
                    };
                    let rels_xml = if cached.pkg.has_part(&rels_path) {
                        cached
                            .pkg
                            .read_part_string(&rels_path)
                            .map_err(|e| e.to_string())?
                    } else {
                        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#.to_string()
                    };
                    let items = list_hyperlinks(part_xml, &rels_xml).map_err(|e| e.to_string())?;
                    serde_json::to_value(items).map_err(|e| e.to_string())
                }
                "check" => {
                    let rep = build_link_check_report_for_part(&input, opt_str(args, "part"))?;
                    serde_json::to_value(rep).map_err(|e| e.to_string())
                }
                "add" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let res = apply_link_add(
                        &mut pkg,
                        opt_str(args, "para"),
                        opt_str(args, "anchor"),
                        req_str(args, "target_text")?,
                        req_str(args, "url")?,
                    )?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "r_id": res.r_id,
                        "url": res.url,
                        "para_idx": res.para_idx,
                        "target_text": res.target_text,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "update" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let applied = apply_link_update(
                        &mut pkg,
                        opt_str(args, "old_url"),
                        opt_str(args, "r_id"),
                        req_str(args, "new_url")?,
                        opt_bool(args, "update_text", false),
                        opt_str(args, "new_text"),
                        opt_str(args, "part"),
                    )?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "part": applied.part,
                        "rels_part": applied.rels_part,
                        "matched_r_ids": applied.result.matched_r_ids,
                        "old_urls": applied.result.old_urls,
                        "new_url": applied.result.new_url,
                        "rels_updated": applied.result.rels_updated,
                        "hyperlinks_matched": applied.result.hyperlinks_matched,
                        "text_updated": applied.result.text_updated,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                other => Err(format!(
                    "unknown wordx_link action '{other}' (expected list|add|update|check)"
                )),
            }
        }
        "wordx_export" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let action = req_str(args, "action")?;
            match action {
                "pdf" => {
                    let out_pdf = sandbox.check_write_path(Path::new(req_str(args, "output")?))?;
                    let pre_sha = if out_pdf.exists() {
                        sha256_file_hex(&out_pdf).ok()
                    } else {
                        None
                    };
                    let rep = apply_export_pdf(&input, &out_pdf)?;
                    let post_sha = if out_pdf.exists() {
                        sha256_file_hex(&out_pdf).ok()
                    } else {
                        pre_sha.clone()
                    };
                    *write_hashes = Some(WriteHashes {
                        sha256_before: pre_sha,
                        sha256_after: post_sha,
                    });
                    serde_json::to_value(rep).map_err(|e| e.to_string())
                }
                "pages" => {
                    let out_dir = sandbox.check_write_path(Path::new(req_str(args, "out_dir")?))?;
                    let dpi = opt_usize(args, "dpi").unwrap_or(150) as u32;
                    let rep = apply_export_pages(&input, &out_dir, dpi)?;
                    *write_hashes = Some(WriteHashes {
                        sha256_before: None,
                        sha256_after: None,
                    });
                    serde_json::to_value(rep).map_err(|e| e.to_string())
                }
                "md" => {
                    let out_md = match opt_str(args, "output") {
                        Some(p) => Some(sandbox.check_write_path(Path::new(p))?),
                        None => None,
                    };
                    let extract_dir = match opt_str(args, "extract_media") {
                        Some(p) => Some(sandbox.check_write_path(Path::new(p))?),
                        None => None,
                    };
                    let view = opt_str(args, "view").unwrap_or("final");
                    let frontmatter = opt_bool(args, "frontmatter", false);
                    let include_comments = opt_bool(args, "include_comments", false);
                    let section = opt_str(args, "section");
                    let pre_sha = out_md
                        .as_deref()
                        .filter(|p| p.exists())
                        .and_then(|p| sha256_file_hex(p).ok());
                    let (rep, _) = apply_export_md_with_opts(
                        &input,
                        out_md.as_deref(),
                        extract_dir.as_deref(),
                        view,
                        frontmatter,
                        include_comments,
                        section,
                    )?;
                    if out_md.is_some() || extract_dir.is_some() {
                        let post_sha = out_md
                            .as_deref()
                            .filter(|p| p.exists())
                            .and_then(|p| sha256_file_hex(p).ok());
                        *write_hashes = Some(WriteHashes {
                            sha256_before: pre_sha,
                            sha256_after: post_sha,
                        });
                    }
                    serde_json::to_value(rep).map_err(|e| e.to_string())
                }
                other => Err(format!(
                    "unknown wordx_export action '{other}' (expected pdf|pages|md)"
                )),
            }
        }
        "wordx_cite_bib_init" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let rep =
                apply_cite_bib_init(&mut pkg, opt_str(args, "after"), opt_str(args, "style"))?;
            let sr = mcp_commit_package(
                &mut pkg,
                &input,
                &dest,
                false,
                mcp_commit_opts(args, cfg, dry_run),
                write_hashes,
            )?;
            Ok(json!({
                "report": rep,
                "dry_run": dry_run,
                "destination": sr.map(|r| r.destination.display().to_string())
            }))
        }
        "wordx_cite_edit" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dry_run = opt_bool(args, "dry_run", false);
            let action = opt_str(args, "action");
            let dest = if dry_run && matches!(action, Some("relink" | "repair")) {
                sandbox.check_dry_run_output_path(&dest_raw)?
            } else {
                sandbox.check_write_path(&dest_raw)?
            };

            if action == Some("relink") {
                return mcp_cite_relink(
                    args,
                    sandbox,
                    cfg,
                    &input,
                    &dest,
                    dry_run,
                    write_hashes,
                    true,
                );
            }

            if action == Some("repair") {
                return mcp_cite_repair(args, cfg, &input, &dest, dry_run, write_hashes, true);
            }

            if action == Some("remove") {
                let fields = match args
                    .get("fields")
                    .or_else(|| args.get("field_ids"))
                    .or_else(|| args.get("field"))
                {
                    None | Some(Value::Null) => Vec::new(),
                    Some(Value::String(s)) => s
                        .split(',')
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(str::to_string)
                        .collect(),
                    Some(Value::Number(n)) => vec![n.to_string()],
                    Some(Value::Array(arr)) => {
                        let mut out = Vec::with_capacity(arr.len());
                        for item in arr {
                            if let Some(s) = item.as_str() {
                                if !s.trim().is_empty() {
                                    out.push(s.trim().to_string());
                                }
                            } else if let Some(n) = item.as_u64() {
                                out.push(n.to_string());
                            } else {
                                return Err(
                                    "invalid 'fields' array entry (expected string or integer)"
                                        .to_string(),
                                );
                            }
                        }
                        out
                    }
                    Some(_) => {
                        return Err(
                            "invalid 'fields' (expected string, integer, or array)".to_string()
                        );
                    }
                };
                let keys = parse_str_list_arg(args, "keys");
                let track = opt_bool(args, "track", false);
                let author = opt_str(args, "author").unwrap_or(&cfg.author);
                let sync_previews = opt_bool(args, "sync_previews", true);
                let style_mode = opt_str(args, "style_mode");
                let trim_whitespace = opt_bool(args, "trim_whitespace", true);
                let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                let rep = apply_cite_remove(
                    &mut pkg,
                    &fields,
                    &keys,
                    track,
                    Some(author),
                    sync_previews,
                    style_mode,
                    trim_whitespace,
                )?;
                let sr = mcp_commit_package(
                    &mut pkg,
                    &input,
                    &dest,
                    track,
                    mcp_commit_opts(args, cfg, dry_run),
                    write_hashes,
                )?;
                return Ok(json!({
                    "action": "remove",
                    "report": rep,
                    "dry_run": dry_run,
                    "destination": sr.map(|r| wordx_cite::redact_home_path(&r.destination.display().to_string()))
                }));
            }

            let merge_adjacent = opt_bool(args, "merge_adjacent", false);
            let merge_fields: Vec<String> = args
                .get("merge_fields")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();

            if action == Some("merge") || merge_adjacent || !merge_fields.is_empty() {
                let style_mode = opt_str(args, "style_mode");
                let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                let rep = apply_cite_merge(&mut pkg, &merge_fields, merge_adjacent, style_mode)?;
                let commit_opts = mcp_commit_opts(args, cfg, dry_run);
                let sr =
                    mcp_commit_package(&mut pkg, &input, &dest, false, commit_opts, write_hashes)?;
                return Ok(json!({
                    "report": rep,
                    "dry_run": dry_run,
                    "destination": sr.map(|r| wordx_cite::redact_home_path(&r.destination.display().to_string()))
                }));
            }

            if let Some(other) = action.filter(|a| *a != "edit") {
                return Err(format!(
                    "unknown wordx_cite_edit action '{other}' (expected edit|remove|merge|repair|relink)"
                ));
            }

            let field = req_str(args, "field")?;
            let append_keys: Vec<String> = args
                .get("append_keys")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let remove_keys: Vec<String> = args
                .get("remove_keys")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let explicit_db = match opt_str(args, "db") {
                Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                None => None,
            };
            let bib_file = match opt_str(args, "bib") {
                Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                None => None,
            };
            let library = opt_str(args, "library").or_else(|| opt_str(args, "group"));
            let item_specs_str = args.get("item_specs").and_then(|v| match v {
                Value::String(s) => Some(s.clone()),
                Value::Null => None,
                other => serde_json::to_string(other).ok(),
            });
            let update_attrs_str = args.get("update_attrs").and_then(|v| match v {
                Value::String(s) => Some(s.clone()),
                Value::Null => None,
                other => serde_json::to_string(other).ok(),
            });
            let allow_delete = opt_bool(args, "allow_delete", false);
            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let rep = apply_cite_edit_with_specs_in_library_with_opts(
                &mut pkg,
                field,
                &append_keys,
                &remove_keys,
                opt_str(args, "locator"),
                opt_str(args, "label"),
                opt_str(args, "prefix"),
                opt_str(args, "suffix"),
                opt_bool(args, "suppress_author", false)
                    || opt_bool(args, "suppress-author", false),
                item_specs_str.as_deref(),
                update_attrs_str.as_deref(),
                explicit_db.as_deref(),
                cfg.zotero_db_path.as_deref(),
                bib_file.as_deref(),
                library,
                allow_delete,
            )?;
            let sr = mcp_commit_package(
                &mut pkg,
                &input,
                &dest,
                false,
                mcp_commit_opts(args, cfg, dry_run),
                write_hashes,
            )?;
            Ok(json!({
                "report": rep,
                "dry_run": dry_run,
                "destination": sr.map(|r| r.destination.display().to_string())
            }))
        }
        "wordx_cite_sync_preview" => {
            let action = opt_str(args, "action").unwrap_or("sync");
            match action {
                "styles_list" => {
                    let styles_dir = match opt_str(args, "styles_dir") {
                        Some(d) => Some(sandbox.check_read_path(Path::new(d))?),
                        None => None,
                    };
                    let fmt = opt_str(args, "format");
                    let builtin_only = opt_bool(args, "builtin_only", false);
                    let rep = apply_cite_styles_list(styles_dir.as_deref(), fmt, builtin_only)?;
                    return serde_json::to_value(rep).map_err(|e| e.to_string());
                }
                "styles_search" => {
                    let query = req_str(args, "query")?;
                    let styles_dir = match opt_str(args, "styles_dir") {
                        Some(d) => Some(sandbox.check_read_path(Path::new(d))?),
                        None => None,
                    };
                    if opt_bool(args, "remote", false) {
                        let limit = args
                            .get("limit")
                            .and_then(Value::as_u64)
                            .map(|n| n as usize)
                            .unwrap_or(50);
                        let remote_opts = wordx_cite::CslRemoteSearchOptions {
                            source: opt_str(args, "source").map(str::to_string),
                            index_url: opt_str(args, "index_url").map(str::to_string),
                            allow_http: opt_bool(args, "allow_http", false),
                            limit,
                            configured_sources: cfg.to_csl_source_overrides(),
                        };
                        let rep = apply_cite_styles_search_remote(
                            query,
                            styles_dir.as_deref(),
                            &remote_opts,
                        )?;
                        return serde_json::to_value(rep).map_err(|e| e.to_string());
                    }
                    let rep = apply_cite_styles_search(query, styles_dir.as_deref())?;
                    return serde_json::to_value(rep).map_err(|e| e.to_string());
                }
                "styles_info" => {
                    let style_ref = opt_str(args, "style_ref")
                        .or_else(|| opt_str(args, "style"))
                        .ok_or_else(|| "missing required 'style_ref' parameter".to_string())?;
                    let checked_style_ref = validate_mcp_style_ref(style_ref, sandbox)?;
                    let styles_dir = match opt_str(args, "styles_dir") {
                        Some(d) => Some(sandbox.check_read_path(Path::new(d))?),
                        None => None,
                    };
                    let rep = apply_cite_styles_info(&checked_style_ref, styles_dir.as_deref())?;
                    return serde_json::to_value(rep).map_err(|e| e.to_string());
                }
                "styles_install" => {
                    let csl_file =
                        sandbox.check_read_path(Path::new(req_str(args, "csl_file")?))?;
                    let styles_dir = match opt_str(args, "styles_dir") {
                        Some(d) => Some(sandbox.check_write_path(Path::new(d))?),
                        None => {
                            let discovered = wordx_cite::discover_zotero_styles_dir(None, None)
                                .ok_or_else(|| {
                                    "unable to determine Zotero styles directory; pass styles_dir"
                                        .to_string()
                                })?;
                            Some(sandbox.check_write_path(&discovered)?)
                        }
                    };
                    let dry_run = opt_bool(args, "dry_run", false);
                    let rep = apply_cite_styles_install(&csl_file, styles_dir.as_deref(), dry_run)?;
                    *write_hashes = Some(WriteHashes {
                        sha256_before: None,
                        sha256_after: None,
                    });
                    return serde_json::to_value(rep).map_err(|e| e.to_string());
                }
                "styles_fetch" => {
                    let slug_or_url = opt_str(args, "slug_or_url")
                        .or_else(|| opt_str(args, "style"))
                        .or_else(|| opt_str(args, "slug"))
                        .ok_or_else(|| "missing required 'slug_or_url' parameter".to_string())?;
                    let checked_ref = validate_mcp_style_ref(slug_or_url, sandbox)?;
                    let styles_dir = match opt_str(args, "styles_dir") {
                        Some(d) => Some(sandbox.check_write_path(Path::new(d))?),
                        None => {
                            let discovered = wordx_cite::discover_zotero_styles_dir(None, None)
                                .ok_or_else(|| {
                                    "unable to determine CSL styles directory; pass styles_dir"
                                        .to_string()
                                })?;
                            Some(sandbox.check_write_path(&discovered)?)
                        }
                    };
                    let dry_run = opt_bool(args, "dry_run", false);
                    let fetch_opts = wordx_cite::CslFetchOptions {
                        source: opt_str(args, "source").map(str::to_string),
                        repo_url: opt_str(args, "repo_url").map(str::to_string),
                        allow_http: opt_bool(args, "allow_http", false),
                        dry_run,
                        configured_sources: cfg.to_csl_source_overrides(),
                    };
                    let rep =
                        apply_cite_styles_fetch(&checked_ref, styles_dir.as_deref(), &fetch_opts)?;
                    *write_hashes = Some(WriteHashes {
                        sha256_before: None,
                        sha256_after: None,
                    });
                    return serde_json::to_value(rep).map_err(|e| e.to_string());
                }
                "styles_remove" => {
                    let slug = opt_str(args, "slug")
                        .or_else(|| opt_str(args, "style_ref"))
                        .or_else(|| opt_str(args, "style"))
                        .ok_or_else(|| "missing required 'slug' parameter".to_string())?;
                    let styles_dir = match opt_str(args, "styles_dir") {
                        Some(d) => Some(sandbox.check_write_path(Path::new(d))?),
                        None => {
                            let discovered = wordx_cite::discover_zotero_styles_dir(None, None)
                                .ok_or_else(|| {
                                    "unable to determine CSL styles directory; pass styles_dir"
                                        .to_string()
                                })?;
                            Some(sandbox.check_write_path(&discovered)?)
                        }
                    };
                    let dry_run = opt_bool(args, "dry_run", false);
                    let rep = apply_cite_styles_remove(slug, styles_dir.as_deref(), dry_run)?;
                    *write_hashes = Some(WriteHashes {
                        sha256_before: None,
                        sha256_after: None,
                    });
                    return serde_json::to_value(rep).map_err(|e| e.to_string());
                }
                "import" => {
                    let dry_run = opt_bool(args, "dry_run", false);
                    if sandbox.is_read_only() && !dry_run {
                        return Err(
                            "MCP server is running in --read-only mode; wordx_cite_sync_preview action='import' requires dry_run=true".to_string(),
                        );
                    }
                    let mut files = Vec::new();
                    if let Some(arr) = args.get("files").and_then(Value::as_array) {
                        for entry in arr {
                            let raw = entry.as_str().ok_or_else(|| {
                                "invalid 'files' array entry for action='import': expected string path".to_string()
                            })?;
                            files.push(sandbox.check_read_path(Path::new(raw))?);
                        }
                    } else if let Some(single) = opt_str(args, "file") {
                        files.push(sandbox.check_read_path(Path::new(single))?);
                    }
                    if files.is_empty() {
                        return Err(
                            "missing required argument 'files' (array of .bib/.ris/.json paths) for action='import'".to_string(),
                        );
                    }
                    let collection = opt_str(args, "collection");
                    let mut tags = Vec::new();
                    if let Some(arr) = args.get("tags").and_then(Value::as_array) {
                        for entry in arr {
                            let s = entry.as_str().ok_or_else(|| {
                                "invalid 'tags' array entry for action='import': expected string".to_string()
                            })?;
                            if !s.trim().is_empty() {
                                tags.push(s.trim().to_string());
                            }
                        }
                    }
                    let explicit_db = match opt_str(args, "db") {
                        Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                        None => None,
                    };
                    let port = match args.get("port").and_then(Value::as_u64) {
                        Some(n) => {
                            let p = u16::try_from(n)
                                .ok()
                                .filter(|&v| v > 0)
                                .ok_or_else(|| format!("invalid Zotero Connector port '{n}'"))?;
                            Some(p)
                        }
                        None => None,
                    };
                    let skip_duplicates = opt_bool(args, "skip_duplicates", true);
                    let split_cjk_names = opt_bool(args, "split_cjk_names", false);
                    let auto_language = opt_bool(args, "auto_language", false);
                    let library = opt_str(args, "library")
                        .or_else(|| opt_str(args, "group"))
                        .map(str::to_string);
                    let report = apply_cite_import_with_opts(
                        &files,
                        &wordx_cite::CiteImportOptions {
                            collection: collection.map(str::to_string),
                            tags,
                            db: explicit_db,
                            config_db: cfg.zotero_db_path.clone(),
                            port,
                            skip_duplicates,
                            split_cjk_names,
                            auto_language,
                            library,
                            dry_run,
                        },
                    )?;
                    *write_hashes = Some(WriteHashes {
                        sha256_before: None,
                        sha256_after: None,
                    });
                    return serde_json::to_value(report).map_err(|e| e.to_string());
                }
                _ => {}
            }

            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            match action {
                "prefs_get" => {
                    let pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let rep = apply_cite_prefs_get(&pkg)?;
                    serde_json::to_value(rep).map_err(|e| e.to_string())
                }
                "prefs_set" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let patch = ZoteroPrefsPatch {
                        style_id: opt_str(args, "style").map(str::to_string),
                        locale: opt_str(args, "locale").map(str::to_string),
                        has_bibliography: args.get("has_bibliography").and_then(|v| v.as_bool()),
                        delay_citation_updates: args
                            .get("delay_citation_updates")
                            .and_then(|v| v.as_bool()),
                        automatic_journal_abbreviations: args
                            .get("automatic_journal_abbreviations")
                            .and_then(|v| v.as_bool()),
                        store_references: args.get("store_references").and_then(|v| v.as_bool()),
                        field_type: opt_str(args, "field_type").map(str::to_string),
                        note_type: opt_str(args, "note_type").map(str::to_string),
                    };
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let (prefs, changed, custom_props_created) =
                        apply_cite_prefs_set(&mut pkg, &patch)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "prefs": prefs,
                        "changed": changed,
                        "custom_props_created": custom_props_created,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "sync" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let with_bib = opt_bool(args, "with_bib", false);
                    let bilingual = opt_bool(args, "bilingual", false);
                    let author_case =
                        parse_author_case(opt_str(args, "author_case").unwrap_or("upper"))?;
                    let mode =
                        parse_preview_cite_style(opt_str(args, "style_mode").unwrap_or("nature"))?;
                    let csl_ref = match opt_str(args, "csl") {
                        Some(raw) => Some(validate_mcp_style_ref(raw, sandbox)?),
                        None => None,
                    };
                    let styles_dir = match opt_str(args, "styles_dir") {
                        Some(d) => Some(sandbox.check_read_path(Path::new(d))?),
                        None => None,
                    };
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let rep = apply_cite_sync_preview_with_csl(
                        &mut pkg,
                        mode,
                        csl_ref.as_deref(),
                        styles_dir.as_deref(),
                        wordx_cite::SyncPreviewOptions {
                            with_bib,
                            bilingual,
                            author_case,
                        },
                    )?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "sync_itemdata" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dry_run = opt_bool(args, "dry_run", false);
                    let dest = if dry_run {
                        sandbox.check_dry_run_output_path(&dest_raw)?
                    } else {
                        sandbox.check_write_path(&dest_raw)?
                    };
                    let from_json_path = opt_str(args, "from_json");
                    let items_json_val = args.get("items_json").filter(|v| !v.is_null());
                    if from_json_path.is_some() && items_json_val.is_some() {
                        return Err(
                            "specify either 'from_json' or 'items_json', not both".to_string()
                        );
                    }
                    let csl_items: Vec<Value> = if let Some(path_str) = from_json_path {
                        let checked = sandbox.check_read_path(Path::new(path_str))?;
                        read_csl_json_items_file(&checked)?
                    } else if let Some(val) = items_json_val {
                        match val {
                            Value::Array(arr) => arr.clone(),
                            Value::Object(map) => match map.get("items") {
                                Some(Value::Array(arr)) => arr.clone(),
                                _ => {
                                    return Err(
                                        "invalid 'items_json' object (expected {\"items\": [...]})"
                                            .to_string(),
                                    );
                                }
                            },
                            Value::String(s) => parse_csl_json_items_str(s)?,
                            _ => {
                                return Err(
                                    "invalid 'items_json' (expected array, {\"items\":[...]}, or JSON string)"
                                        .to_string(),
                                );
                            }
                        }
                    } else {
                        Vec::new()
                    };
                    let detach_stale_uris = opt_bool(args, "detach_stale_uris", false);
                    let mut detach_uris = Vec::new();
                    match args.get("detach_uris") {
                        None | Some(Value::Null) => {}
                        Some(Value::Array(arr)) => {
                            for entry in arr {
                                let s = entry.as_str().ok_or_else(|| {
                                    "invalid 'detach_uris' array entry (expected string)"
                                        .to_string()
                                })?;
                                if !s.trim().is_empty() {
                                    detach_uris.push(s.trim().to_string());
                                }
                            }
                        }
                        Some(Value::String(s)) => {
                            for tok in s.split(',') {
                                if !tok.trim().is_empty() {
                                    detach_uris.push(tok.trim().to_string());
                                }
                            }
                        }
                        Some(_) => {
                            return Err(
                                "invalid 'detach_uris' (expected string array or comma-separated string)"
                                    .to_string(),
                            );
                        }
                    }
                    if from_json_path.is_none()
                        && items_json_val.is_none()
                        && !detach_stale_uris
                        && detach_uris.is_empty()
                    {
                        return Err(
                            "action='sync_itemdata' requires 'from_json', 'items_json', 'detach_stale_uris', or 'detach_uris'"
                                .to_string(),
                        );
                    }
                    let commit_opts = mcp_commit_opts(args, cfg, dry_run);
                    let has_if_match = commit_opts.expected_sha256.is_some();
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let rep = apply_cite_sync_itemdata(
                        &mut pkg,
                        &csl_items,
                        &SyncItemDataOptions {
                            dry_run,
                            detach_stale_uris,
                            detach_uris,
                        },
                    )?;
                    let changed =
                        rep.fields_updated > 0 || rep.items_updated > 0 || rep.uris_detached > 0;
                    let sr = if (!dry_run && (changed || opt_str(args, "output").is_some()))
                        || (has_if_match
                            && (dry_run || changed || opt_str(args, "output").is_some()))
                    {
                        mcp_commit_package(
                            &mut pkg,
                            &input,
                            &dest,
                            false,
                            commit_opts,
                            write_hashes,
                        )?
                    } else {
                        *write_hashes = Some(WriteHashes::from_commit(&dest, dry_run, None));
                        None
                    };
                    Ok(json!({
                        "action": "sync_itemdata",
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "repair" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dry_run = opt_bool(args, "dry_run", false);
                    let dest = if dry_run {
                        sandbox.check_dry_run_output_path(&dest_raw)?
                    } else {
                        sandbox.check_write_path(&dest_raw)?
                    };
                    mcp_cite_repair(args, cfg, &input, &dest, dry_run, write_hashes, false)
                }
                "upgrade_temp" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let explicit_db = match opt_str(args, "db") {
                        Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                        None => None,
                    };
                    let bib_file = match opt_str(args, "bib") {
                        Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                        None => None,
                    };
                    let library = opt_str(args, "library").or_else(|| opt_str(args, "group"));
                    let superscript = opt_bool(args, "superscript", false);
                    let commit_opts = mcp_commit_opts(args, cfg, dry_run);
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let rep = apply_cite_upgrade_temp_in_library(
                        &mut pkg,
                        explicit_db.as_deref(),
                        cfg.zotero_db_path.as_deref(),
                        bib_file.as_deref(),
                        library,
                        superscript,
                    )?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        commit_opts,
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "relink" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dry_run = opt_bool(args, "dry_run", false);
                    let dest = if dry_run {
                        sandbox.check_dry_run_output_path(&dest_raw)?
                    } else {
                        sandbox.check_write_path(&dest_raw)?
                    };
                    mcp_cite_relink(
                        args,
                        sandbox,
                        cfg,
                        &input,
                        &dest,
                        dry_run,
                        write_hashes,
                        false,
                    )
                }
                "unformat_endnote" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let commit_opts = mcp_commit_opts(args, cfg, dry_run);
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let rep = apply_cite_unformat_endnote(&mut pkg)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        commit_opts,
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "switch_style" => {
                    let style_raw = req_str(args, "style")?;
                    let style_checked = validate_mcp_style_ref(style_raw, sandbox)?;
                    let auto_fetch = opt_bool(args, "auto_fetch", false);
                    let styles_dir = match opt_str(args, "styles_dir") {
                        Some(d) => {
                            if auto_fetch {
                                Some(sandbox.check_write_path(Path::new(d))?)
                            } else {
                                Some(sandbox.check_read_path(Path::new(d))?)
                            }
                        }
                        None => {
                            if auto_fetch {
                                let discovered = wordx_cite::discover_zotero_styles_dir(None, None)
                                    .ok_or_else(|| {
                                        "unable to determine CSL styles directory; pass styles_dir"
                                            .to_string()
                                    })?;
                                Some(sandbox.check_write_path(&discovered)?)
                            } else {
                                None
                            }
                        }
                    };
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let commit_opts = mcp_commit_opts(args, cfg, dry_run);
                    let switch_opts = CiteSwitchStyleOptions {
                        style: style_checked,
                        locale: opt_str(args, "locale").map(str::to_string),
                        sync_preview: opt_bool(args, "sync_preview", true),
                        with_bib: opt_bool(args, "with_bib", false),
                        init_bib_after: opt_str(args, "init_bib_after").map(str::to_string),
                        styles_dir,
                        auto_fetch,
                        source: opt_str(args, "source").map(str::to_string),
                        repo_url: opt_str(args, "repo_url").map(str::to_string),
                        allow_http: opt_bool(args, "allow_http", false),
                        configured_sources: cfg.to_csl_source_overrides(),
                        dry_run,
                    };
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let mut rep = apply_cite_switch_style(&mut pkg, &switch_opts)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        commit_opts,
                        write_hashes,
                    )?;
                    rep.dry_run = dry_run;
                    rep.destination = sr.map(|r| {
                        wordx_cite::redact_home_path(&r.destination.display().to_string())
                    });
                    serde_json::to_value(rep).map_err(|e| e.to_string())
                }
                other => Err(format!(
                    "unknown wordx_cite_sync_preview action '{other}' (expected sync|prefs_get|prefs_set|repair|upgrade_temp|relink|unformat_endnote|styles_list|styles_search|styles_info|styles_install|styles_fetch|styles_remove|import|switch_style)"
                )),
            }
        }
        "wordx_list" => {
            let action = req_str(args, "action")?;
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            match action {
                "ls" => {
                    let cached = doc_cache.get_or_load(&input)?;
                    let num_xml = cached.pkg.read_part_string("word/numbering.xml").ok();
                    let items = list_numbered_paragraphs(&cached.doc_xml, num_xml.as_deref())
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(items).map_err(|e| e.to_string())
                }
                "add" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let kind = opt_str(args, "kind").unwrap_or("bullet");
                    let items_arr =
                        args.get("items")
                            .and_then(|v| v.as_array())
                            .ok_or_else(|| {
                                "missing string array 'items' for wordx_list add".to_string()
                            })?;
                    let items_raw: Vec<String> = items_arr
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect();
                    let parsed = parse_list_items_input(&items_raw, "|")?;
                    let list_opts = AddListOptions {
                        num_id: opt_usize(args, "num_id").map(|n| n as u64),
                        restart: opt_bool(args, "restart", false),
                        start: opt_usize(args, "start").map(|n| n as u64),
                    };
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let (rep, new_ids) = apply_list_add_with_opts(
                        &mut pkg,
                        kind,
                        opt_str(args, "after"),
                        &parsed,
                        &list_opts,
                    )?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "inserted_para_indices": new_ids,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "restart" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let range = req_str(args, "range")?;
                    let start = opt_usize(args, "start").map(|n| n as u64).unwrap_or(1);
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let res = apply_list_restart(&mut pkg, range, start)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "new_num_id": res.new_num_id,
                        "abstract_num_id": res.abstract_num_id,
                        "start": res.start,
                        "paragraphs_updated": res.paragraphs_updated,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                other => Err(format!(
                    "unknown wordx_list action '{other}' (expected ls|add|restart)"
                )),
            }
        }
        "wordx_header_footer" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let action = req_str(args, "action")?;
            let slot_raw = opt_str(args, "slot").unwrap_or("header");
            let slot = HeaderFooterSlot::parse(slot_raw).map_err(|e| e.to_string())?;
            let section_idx = opt_usize(args, "section").unwrap_or(0);
            let kind_raw = opt_str(args, "kind").unwrap_or("default");

            match action {
                "list" => {
                    let cached = doc_cache.get_or_load(&input)?;
                    let rep = apply_header_footer_list(&cached.pkg)?;
                    Ok(json!(rep))
                }
                "set" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let even_odd = opt_even_odd(args)?;
                    let res = apply_header_footer_set_with_even_odd(
                        &mut pkg,
                        section_idx,
                        slot,
                        kind_raw,
                        opt_str(args, "text"),
                        opt_str(args, "align"),
                        opt_bool(args, "page_num", false),
                        opt_bool(args, "num_pages", false),
                        opt_str(args, "style_ref"),
                        opt_bool_strict(args, "title_pg")?,
                        even_odd,
                    )?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "section_idx": res.section_idx,
                        "slot": res.slot,
                        "kind": res.kind,
                        "r_id": res.r_id,
                        "part_path": res.part_path,
                        "created_new_part": res.created_new_part,
                        "title_pg_enabled": res.title_pg_enabled,
                        "even_and_odd_enabled": res.even_and_odd_enabled,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "unlink" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let res = apply_header_footer_unlink(&mut pkg, section_idx, slot, kind_raw)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "section_idx": res.section_idx,
                        "slot": res.slot,
                        "kind": res.kind,
                        "old_r_id": res.old_r_id,
                        "old_part_path": res.old_part_path,
                        "new_r_id": res.new_r_id,
                        "new_part_path": res.new_part_path,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                other => Err(format!(
                    "unknown wordx_header_footer action '{other}' (expected list|set|unlink)"
                )),
            }
        }
        "wordx_sdt" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let action = req_str(args, "action")?;
            match action {
                "list" => {
                    let cached = doc_cache.get_or_load(&input)?;
                    let items = sdt_list(&cached.doc_xml).map_err(|e| e.to_string())?;
                    serde_json::to_value(items).map_err(|e| e.to_string())
                }
                "get" => {
                    let selector = SdtSelector::from_args(
                        opt_usize(args, "idx"),
                        opt_str(args, "id"),
                        opt_str(args, "tag"),
                        opt_str(args, "alias"),
                    )
                    .map_err(|e| e.to_string())?;
                    let cached = doc_cache.get_or_load(&input)?;
                    let detail = sdt_get(&cached.doc_xml, &selector).map_err(|e| e.to_string())?;
                    serde_json::to_value(detail).map_err(|e| e.to_string())
                }
                "set" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let text = req_str(args, "text")?;
                    let force = opt_bool(args, "force", false);
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let rep = apply_sdt_set(
                        &mut pkg,
                        opt_usize(args, "idx"),
                        opt_str(args, "id"),
                        opt_str(args, "tag"),
                        opt_str(args, "alias"),
                        text,
                        force,
                    )?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                other => Err(format!(
                    "unknown wordx_sdt action '{other}' (expected list|get|set)"
                )),
            }
        }
        "wordx_bookmark" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let action = req_str(args, "action")?;
            match action {
                "list" => {
                    let include_internal = opt_bool(args, "all", false);
                    let cached = doc_cache.get_or_load(&input)?;
                    let items = list_bookmarks(&cached.doc_xml, include_internal)
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(items).map_err(|e| e.to_string())
                }
                "add" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let name = req_str(args, "name")?;
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let res = apply_bookmark_add(
                        &mut pkg,
                        opt_str(args, "para"),
                        opt_str(args, "anchor"),
                        name,
                        opt_str(args, "text"),
                    )?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "id": res.id,
                        "name": res.name,
                        "para_idx": res.para_idx,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "delete" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let res = apply_bookmark_delete(
                        &mut pkg,
                        opt_str(args, "name"),
                        opt_str(args, "id"),
                    )?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "removed_starts": res.removed_starts,
                        "removed_ends": res.removed_ends,
                        "ids": res.ids,
                        "names": res.names,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                other => Err(format!(
                    "unknown wordx_bookmark action '{other}' (expected list|add|delete)"
                )),
            }
        }
        "wordx_meta" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let action = req_str(args, "action")?;
            match action {
                "get" => {
                    let cached = doc_cache.get_or_load(&input)?;
                    let rep = apply_meta_get(&cached.pkg)?;
                    serde_json::to_value(rep).map_err(|e| e.to_string())
                }
                "set" => {
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);

                    let custom_pairs = match args.get("custom") {
                        Some(cval) => parse_custom_json_value(cval)?,
                        None => Vec::new(),
                    };

                    let spec = MetaSetSpec {
                        title: opt_str(args, "title").map(str::to_string),
                        creator: opt_str(args, "creator").map(str::to_string),
                        subject: opt_str(args, "subject").map(str::to_string),
                        description: opt_str(args, "description").map(str::to_string),
                        keywords: opt_str(args, "keywords").map(str::to_string),
                        category: opt_str(args, "category").map(str::to_string),
                        last_modified_by: opt_str(args, "last_modified_by").map(str::to_string),
                        company: opt_str(args, "company").map(str::to_string),
                        manager: opt_str(args, "manager").map(str::to_string),
                        custom: custom_pairs,
                    };

                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let res = apply_meta_set_pkg(&mut pkg, &spec)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "core_fields_set": res.core_fields_set,
                        "app_fields_set": res.app_fields_set,
                        "custom_fields_set": res.custom_fields_set,
                        "zotero_prefs_preserved": res.zotero_prefs_preserved,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "style_import" => {
                    let from_path = sandbox.check_read_path(Path::new(req_str(args, "from")?))?;
                    let dest_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&dest_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let include_theme = opt_bool(args, "include_theme", false);
                    let overwrite = opt_bool(args, "overwrite", false);

                    let style_ids: Vec<String> = match args.get("styles") {
                        Some(Value::Array(arr)) => arr
                            .iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect(),
                        Some(Value::String(s)) => s
                            .split(',')
                            .map(str::trim)
                            .filter(|t| !t.is_empty())
                            .map(str::to_string)
                            .collect(),
                        _ => Vec::new(),
                    };

                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let ref_pkg = DocxPackage::open(&from_path).map_err(|e| e.to_string())?;
                    let rep = apply_style_import_pkg(
                        &mut pkg,
                        &ref_pkg,
                        &style_ids,
                        include_theme,
                        overwrite,
                    )?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                other => Err(format!(
                    "unknown wordx_meta action '{other}' (expected get|set|style_import)"
                )),
            }
        }
        "wordx_chart" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let action = req_str(args, "action")?;
            let index_str = match args.get("index") {
                Some(Value::Number(n)) => n
                    .as_u64()
                    .map(|u| u.to_string())
                    .ok_or_else(|| "invalid integer 'index'".to_string())?,
                Some(Value::String(s)) => s.clone(),
                None | Some(Value::Null) => "0".to_string(),
                _ => return Err("argument 'index' must be an integer or string".to_string()),
            };
            match action {
                "list" => {
                    let pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let charts = apply_chart_list(&pkg)?;
                    serde_json::to_value(charts).map_err(|e| e.to_string())
                }
                "inspect" => {
                    let pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let info = apply_chart_inspect(&pkg, &index_str)?;
                    serde_json::to_value(info).map_err(|e| e.to_string())
                }
                "update_data" => {
                    let out_raw = opt_str(args, "output")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| input.clone());
                    let dest = sandbox.check_write_path(&out_raw)?;
                    let dry_run = opt_bool(args, "dry_run", false);
                    let title = opt_str(args, "title").map(str::to_string);
                    let series = opt_usize(args, "series");
                    let series_name = opt_str(args, "series_name").map(str::to_string);
                    let values = match args.get("values") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(s)) => {
                            Some(parse_csv_f64_values(s).map_err(|e| e.to_string())?)
                        }
                        Some(Value::Array(arr)) => {
                            let mut nums = Vec::with_capacity(arr.len());
                            for (i, item) in arr.iter().enumerate() {
                                let v = item
                                    .as_f64()
                                    .or_else(|| {
                                        item.as_str().and_then(|s| s.trim().parse::<f64>().ok())
                                    })
                                    .ok_or_else(|| format!("invalid number in 'values[{i}]'"))?;
                                if !v.is_finite() {
                                    return Err(format!("non-finite float in 'values[{i}]'"));
                                }
                                nums.push(v);
                            }
                            if nums.is_empty() {
                                return Err(
                                    "'values' must contain at least one finite number".to_string()
                                );
                            }
                            Some(nums)
                        }
                        _ => {
                            return Err(
                                "argument 'values' must be a CSV string or array of numbers"
                                    .to_string(),
                            );
                        }
                    };
                    let categories = match args.get("categories") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(s)) => {
                            Some(parse_csv_strings(s).map_err(|e| e.to_string())?)
                        }
                        Some(Value::Array(arr)) => {
                            let mut cats = Vec::with_capacity(arr.len());
                            for (i, item) in arr.iter().enumerate() {
                                let s = item
                                    .as_str()
                                    .map(str::to_string)
                                    .or_else(|| item.as_f64().map(|n| n.to_string()))
                                    .ok_or_else(|| format!("invalid item in 'categories[{i}]'"))?;
                                cats.push(s);
                            }
                            if cats.is_empty() {
                                return Err(
                                    "'categories' must contain at least one item".to_string()
                                );
                            }
                            Some(cats)
                        }
                        _ => {
                            return Err(
                                "argument 'categories' must be a CSV string or array of strings"
                                    .to_string(),
                            );
                        }
                    };
                    let spec = ChartUpdateSpec {
                        title,
                        series,
                        series_name,
                        values,
                        categories,
                    };
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let report = apply_chart_update(&mut pkg, &index_str, &spec)?;
                    let sr = mcp_commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        mcp_commit_opts(args, cfg, dry_run),
                        write_hashes,
                    )?;
                    Ok(json!({
                        "report": report,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                other => Err(format!(
                    "unknown wordx_chart action '{other}' (expected list|inspect|update_data)"
                )),
            }
        }
        other => Err(format!("unknown wordx MCP tool '{other}'")),
    }
}

fn mcp_math_insert_numbered(
    args: &Value,
    sandbox: &McpSandbox,
    cfg: &WordxConfig,
    write_hashes: &mut Option<WriteHashes>,
) -> Result<Value, String> {
    let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
    let dest_raw = opt_str(args, "output")
        .map(PathBuf::from)
        .unwrap_or_else(|| input.clone());
    let dest = sandbox.check_write_path(&dest_raw)?;
    let dry_run = opt_bool(args, "dry_run", false);
    let latex = req_str(args, "latex")?;
    let after = opt_str(args, "after");
    let before = opt_str(args, "before");
    let label = opt_str(args, "label");
    let layout = opt_str(args, "layout");
    let seq = opt_bool(args, "seq", false);

    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
    let rep = apply_math_insert_numbered(&mut pkg, after, before, latex, label, layout, seq)?;
    let sr = mcp_commit_package(
        &mut pkg,
        &input,
        &dest,
        false,
        mcp_commit_opts(args, cfg, dry_run),
        write_hashes,
    )?;
    Ok(json!({
        "report": rep,
        "dry_run": dry_run,
        "destination": sr.map(|r| r.destination.display().to_string())
    }))
}

fn tool_def(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
        }
    })
}

pub fn tool_definitions() -> &'static [Value] {
    static TOOLS: OnceLock<Vec<Value>> = OnceLock::new();
    TOOLS.get_or_init(build_tool_definitions)
}

fn build_tool_definitions() -> Vec<Value> {
    let mut defs = vec![
        tool_def(
            "wordx_new",
            "Create a new valid .docx file from embedded OOXML presets (blank, academic-en, academic-zh, nature, cover-letter), a .dotx template (from_dotx), or Markdown (from_md/md).",
            json!({
                "file": { "type": "string" },
                "preset": { "type": "string", "enum": ["blank", "academic-en", "academic-zh", "nature", "cover-letter"] },
                "from_dotx": { "type": "string", "description": "Path to a macro-free .dotx Word template" },
                "from_md": { "type": "string", "description": "Path to a Markdown file (with optional YAML frontmatter) to populate into the new .docx" },
                "md": { "type": "string", "description": "Inline Markdown content (with optional YAML frontmatter) to populate into the new .docx" },
                "clear_body": { "type": "boolean", "description": "Replace template body content with a single empty paragraph while preserving sectPr/styles/headers" },
                "title": { "type": "string" },
                "author": { "type": "string" },
                "paper": { "type": "string", "enum": ["a4", "letter"] },
                "force": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_inspect",
            "Inspect .docx package parts, namespaces, mc:Ignorable integrity, math, citations, and Track Changes stats (pass fast=true to stream without full DocumentIndex allocation).",
            json!({
                "file": { "type": "string" },
                "fast": { "type": "boolean", "description": "Use streaming scanner without full DocumentIndex construction or citation validation" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_outline",
            "Inspect structural heading hierarchy (p_idx, paraId, style, level), section spans, and per-section table/figure counts.",
            json!({
                "file": { "type": "string" },
                "part": { "type": "string", "description": "Optional part: body|header1|footer1|footnotes|endnotes|word/..." }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_stats",
            "Compute EN/CJK word counts, character counts, reading time, structural totals, optional per-section/body-only filtered breakdowns, and optionally sync docProps/app.xml.",
            json!({
                "file": { "type": "string" },
                "view": { "type": "string", "enum": ["final", "original"] },
                "by_section": { "type": "boolean" },
                "exclude_tables": { "type": "boolean" },
                "include_footnotes": { "type": "boolean" },
                "section": { "type": "string", "description": "Optional heading query to scope word/structure counts to a single section" },
                "body_only": { "type": "boolean", "description": "Exclude References/Bibliography, Acknowledgements, Supplementary, Figure/Table captions, and Appendices" },
                "exclude_refs": { "type": "boolean" },
                "exclude_captions": { "type": "boolean" },
                "exclude_sections": { "description": "Comma-separated section heading names or array of section headings to exclude" },
                "sync_app_xml": { "type": "boolean" },
                "output": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_read",
            "Read .docx paragraphs, textboxes (textbox=list|read), or template placeholders (template_inspect=true) in compact JSON format with view=final|original|markup, optional part, para (string or array of selectors), range, section, style, contains, body_only, headings_only, tables_only, inline_tables, include_notes, include_comments, and cursor/byte-budget pagination.",
            json!({
                "file": { "type": "string" },
                "para": { "type": ["string", "array"], "items": { "type": "string" }, "description": "Optional paragraph selector or array of selectors (p10, p10,p14, p20-p22, p20..p22, id:<paraId>, bm:<name>)" },
                "range": { "type": "string", "description": "Optional range like p0..p40" },
                "section": { "type": "string", "description": "Optional heading query to scope read output to a specific section" },
                "style": { "type": "string", "description": "Optional paragraph style filter (case-insensitive substring)" },
                "contains": { "type": "string", "description": "Optional paragraph text filter (case-insensitive substring)" },
                "body_only": { "type": "boolean" },
                "headings_only": { "type": "boolean" },
                "tables_only": { "type": "boolean" },
                "part": { "type": "string", "description": "Optional part: body|header1|footer1|footnotes|endnotes|word/..." },
                "view": { "type": "string", "enum": ["final", "original", "markup"] },
                "inline_tables": { "type": "boolean", "description": "Collapse table rows into compact pipe-delimited single items" },
                "include_notes": { "type": "boolean", "description": "Attach referenced footnote and endnote snippets to matching paragraphs" },
                "include_comments": { "type": "boolean", "description": "Attach anchored reviewer comment snippets to matching paragraphs" },
                "textbox": { "type": "string", "enum": ["list", "read"], "description": "Optional textbox inspection mode (list all textboxes or read one selected textbox)" },
                "textbox_idx": { "type": "integer", "minimum": 0 },
                "textbox_id": { "type": "string" },
                "textbox_name": { "type": "string" },
                "textbox_anchor": { "type": "string" },
                "template_inspect": { "type": "boolean" },
                "include_sdt": { "type": "boolean" },
                "limit": { "type": "integer", "minimum": 1 },
                "offset": { "type": "integer", "minimum": 0 },
                "cursor": { "type": "string" },
                "max_bytes": { "type": "integer", "minimum": 256 }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_search",
            "Search paragraphs in a .docx part (optionally scoped by para/range/section/style/contains/body_only/headings_only/tables_only) by literal substring or regex with cursor/byte-budget pagination.",
            json!({
                "file": { "type": "string" },
                "pattern": { "type": "string" },
                "part": { "type": "string", "description": "Optional part: body|all|header1|footer1|footnotes|endnotes|comments|word/..." },
                "para": { "type": ["string", "array"], "items": { "type": "string" } },
                "range": { "type": "string" },
                "section": { "type": "string", "description": "Optional heading query to scope search to a single section" },
                "style": { "type": "string" },
                "contains": { "type": "string" },
                "body_only": { "type": "boolean" },
                "headings_only": { "type": "boolean" },
                "tables_only": { "type": "boolean" },
                "regex": { "type": "boolean" },
                "view": { "type": "string", "enum": ["final", "original", "markup"] },
                "limit": { "type": "integer", "minimum": 1 },
                "offset": { "type": "integer", "minimum": 0 },
                "cursor": { "type": "string" },
                "max_bytes": { "type": "integer", "minimum": 256 }
            }),
            &["file", "pattern"],
        ),
        tool_def(
            "wordx_validate",
            "Validate OOXML well-formedness, mc:Ignorable namespaces, duplicate ZIP entries/docPr IDs, unused media bloat, and all Zotero/EndNote/Mendeley/NoteExpress fields.",
            json!({
                "file": { "type": "string" },
                "strict": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_lint",
            "Run general, academic, nature, or submission manuscript linter (optionally scoped by para/range/section/style/contains) with top-level profile, summary, and cursor/byte-budget pagination.",
            json!({
                "file": { "type": "string" },
                "profile": { "type": "string", "enum": ["general", "academic", "nature", "submission"] },
                "para": { "type": ["string", "array"], "items": { "type": "string" } },
                "range": { "type": "string" },
                "section": { "type": "string" },
                "style": { "type": "string" },
                "contains": { "type": "string" },
                "body_only": { "type": "boolean" },
                "headings_only": { "type": "boolean" },
                "tables_only": { "type": "boolean" },
                "include_doc_issues": { "type": "boolean" },
                "limit": { "type": "integer", "minimum": 1 },
                "offset": { "type": "integer", "minimum": 0 },
                "cursor": { "type": "string" },
                "max_bytes": { "type": "integer", "minimum": 256 }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_comments_list",
            "List review comments from word/comments.xml (action=list, default) or export threaded Response-to-Reviewers reports in Markdown/CSV/JSON (action=export).",
            json!({
                "file": { "type": "string" },
                "action": { "type": "string", "enum": ["list", "export"] },
                "format": { "type": "string", "enum": ["md", "csv", "json"] },
                "include_resolved": { "type": "boolean" },
                "author": { "type": "string" },
                "unresolved_only": { "type": "boolean" },
                "limit": { "type": "integer", "minimum": 1 },
                "offset": { "type": "integer", "minimum": 0 },
                "cursor": { "type": "string" },
                "max_bytes": { "type": "integer", "minimum": 256 }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_table_read",
            "List tables in a .docx file, read cell matrix of a table, or export normalized table data as CSV/TSV/Markdown/JSON.",
            json!({
                "file": { "type": "string" },
                "table": { "type": "integer", "minimum": 0 },
                "format": { "type": "string", "enum": ["csv", "tsv", "md", "json"] }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_cite_list",
            "List detected citation and bibliography fields in a .docx file, export embedded Zotero/EndNote references (export=bib|ris|json), list personal/group Zotero libraries (list_libraries=true), or list filtered Zotero/bib library entries with pagination.",
            json!({
                "file": { "type": "string" },
                "export": { "type": "string", "enum": ["bib", "ris", "json"] },
                "output": { "type": "string" },
                "db": { "type": "string" },
                "bib": { "type": "string" },
                "library": { "type": "string" },
                "group": { "type": "string" },
                "list_libraries": { "type": "boolean" },
                "collection": { "type": "string" },
                "recursive": { "type": "boolean" },
                "tag": { "description": "Filter by tag name or array of tag names" },
                "type": { "description": "Filter by Zotero itemType name or array of itemType names" },
                "limit": { "type": "integer", "minimum": 1 },
                "offset": { "type": "integer", "minimum": 0 },
                "cursor": { "type": "string" },
                "max_bytes": { "type": "integer", "minimum": 256 }
            }),
            &[],
        ),
        tool_def(
            "wordx_cite_db_info",
            "Inspect local Zotero SQLite database discovery path, userID, item counts, and optionally personal/group libraries (list_libraries=true) (read-only).",
            json!({
                "db": { "type": "string" },
                "list_libraries": { "type": "boolean" }
            }),
            &[],
        ),
        tool_def(
            "wordx_cite_search",
            "Search local Zotero SQLite (including extra field DOI/PMID/PMCID/arXiv/Citation Key, personal/group library filter, recursive collection, tag, and item type filters), Better BibTeX JSON-RPC (bbt=true), or an external .bib/.ris/.json file (read-only).",
            json!({
                "query": { "type": "string" },
                "limit": { "type": "integer", "minimum": 1 },
                "db": { "type": "string" },
                "bib": { "type": "string" },
                "bbt": { "type": "boolean" },
                "bbt_url": { "type": "string" },
                "library": { "type": "string" },
                "group": { "type": "string" },
                "list_libraries": { "type": "boolean" },
                "collection": { "type": "string" },
                "recursive": { "type": "boolean" },
                "tag": { "description": "Filter by Zotero tag name or array of tag names" },
                "type": { "description": "Filter by Zotero itemType name or array of itemType names" }
            }),
            &[],
        ),
        tool_def(
            "wordx_cite_audit",
            "Deep cross-part citation integrity audit: duplicate citationIDs, orphan fldChars, Track Changes hazards, ZOTERO_PREF_* checks, BCP-47 language tags, modified citation lock states, live Zotero DB URI drift (check_db_uri_drift=true), in-text vs bibliography cross-checks, and missing/stale/uncited reference items (read-only).",
            json!({
                "file": { "type": "string" },
                "db": { "type": "string" },
                "bib": { "type": "string" },
                "library": { "type": "string" },
                "group": { "type": "string" },
                "collection": { "type": "string" },
                "check_db_uri_drift": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_figure_list",
            "List DrawingML figures with paragraph index, rId, media target, and dimensions, or audit DPI/alpha/aspect-ratio/source-dir SHA-256 staleness (audit=true).",
            json!({
                "file": { "type": "string" },
                "audit": { "type": "boolean" },
                "source_dir": { "type": "string" },
                "min_dpi": { "type": "number" },
                "require_opaque": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_format_inspect",
            "Inspect page layout (including gutter, mirror_margins, even_and_odd_headers, and per-section margins), fonts, sizes, colors, alignment (optionally scoped by para/range/section/style/contains), section breaks, style definitions, or word/fontTable.xml embedded fonts (action='fonts').",
            json!({
                "file": { "type": "string" },
                "action": { "type": "string", "enum": ["inspect", "sections", "styles", "fonts"] },
                "para": { "type": ["string", "array"], "items": { "type": "string" } },
                "range": { "type": "string" },
                "section": { "type": "string" },
                "style": { "type": "string" },
                "contains": { "type": "string" },
                "body_only": { "type": "boolean" },
                "headings_only": { "type": "boolean" },
                "tables_only": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_math_render",
            "Compile LaTeX-subset expression into native Word OMML (<m:oMath> / <m:oMathPara>), insert a section-aware numbered display equation when 'file' is provided, or list/replace/delete OMML equations via action=list|replace|delete.",
            json!({
                "action": { "type": "string", "enum": ["render", "insert_numbered", "list", "replace", "delete"] },
                "latex": { "type": "string" },
                "new_latex": { "type": "string" },
                "display": { "type": "boolean" },
                "inline": { "type": "boolean" },
                "numbered": { "type": "boolean" },
                "file": { "type": "string" },
                "output": { "type": "string" },
                "part": { "type": "string" },
                "index": { "type": "integer", "minimum": 0 },
                "para": { "type": ["string", "array"], "items": { "type": "string" } },
                "range": { "type": "string" },
                "section": { "type": "string" },
                "style": { "type": "string" },
                "contains": { "type": "string" },
                "body_only": { "type": "boolean" },
                "headings_only": { "type": "boolean" },
                "tables_only": { "type": "boolean" },
                "nth": { "type": "integer", "minimum": 1 },
                "find": { "type": "string" },
                "after": { "type": "string" },
                "before": { "type": "string" },
                "label": { "type": "string" },
                "layout": { "type": "string", "enum": ["tabs", "table"] },
                "seq": { "type": "boolean" },
                "track": { "type": "boolean" },
                "author": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &[],
        ),
        tool_def(
            "wordx_edit_replace_text",
            "Surgically replace text inside a target paragraph or textbox (including across protected <m:oMath>/field barriers via visible-text anchors or {{MATH}}/{{FIELD}}/{{BARRIER}} placeholders while keeping math & fields untouched), or inspect/fill {{key}} template placeholders across body/tables/headers/footers/notes (supporting rich markup, table-row cloning, --strict, Track Changes, and if_match).",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "part": { "type": "string" },
                "para": { "type": "string" },
                "anchor": { "type": "string" },
                "textbox_idx": { "type": "integer", "minimum": 0 },
                "textbox_id": { "type": "string" },
                "textbox_name": { "type": "string" },
                "textbox_anchor": { "type": "string" },
                "old": { "type": "string" },
                "new": { "type": "string" },
                "all": { "type": "boolean" },
                "plain": { "type": "boolean" },
                "track": { "type": "boolean" },
                "word_diff": { "type": "boolean" },
                "include_sdt": { "type": "boolean" },
                "preserve_vert_align": { "type": "boolean", "description": "Preserve matching inline <w:vertAlign> superscript/subscript spans when replacing text (especially with plain=true)" },
                "author": { "type": "string" },
                "template_action": { "type": "string", "enum": ["inspect", "fill"] },
                "template_data": { "type": "object" },
                "template_data_file": { "type": "string" },
                "strict": { "type": "boolean" },
                "rich": { "type": "boolean" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_edit_insert_paragraph",
            "Insert a new style-matched paragraph before/after an anchor (default action=insert), parse and append Markdown (md/md_file) blocks via PatchSet, or split an existing paragraph into two (action=split_para).",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "action": { "type": "string", "enum": ["insert", "split_para"] },
                "part": { "type": "string" },
                "para": { "type": "string" },
                "anchor": { "type": "string" },
                "after": { "type": "string" },
                "before": { "type": "string" },
                "at_char": { "type": "integer", "minimum": 0 },
                "occurrence": { "type": "integer", "minimum": 1 },
                "text": { "type": "string" },
                "md": { "type": "string" },
                "md_file": { "type": "string" },
                "position": { "type": "string", "enum": ["after", "before"] },
                "plain": { "type": "boolean" },
                "track": { "type": "boolean" },
                "preserve_heading_props": { "type": "boolean", "description": "Preserve cloned <w:keepNext/> and <w:outlineLvl> from heading anchors (default false)" },
                "author": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_edit_delete_paragraph",
            "Delete a paragraph (with Track Changes support and citation guard).",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "para": { "type": "string" },
                "anchor": { "type": "string" },
                "allow_citation_delete": { "type": "boolean" },
                "track": { "type": "boolean" },
                "author": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_table_edit",
            "Modify table cells, insert/append/delete rows, convert tables to text paragraphs, merge/split cells, set column widths, set row/cell/table props (including presets and horizontal alignment), evaluate/set formula fields, apply presets (three-line/apa/ieee/grid), sync/reorder/link table xrefs, or toggle checkboxes.",
            {
                let mut m = match json!({
                    "file": { "type": "string" },
                    "output": { "type": "string" },
                    "action": { "type": "string", "enum": ["set_cell", "append_row", "insert_row", "delete_row", "convert_to_text", "merge", "split", "widths", "props", "style", "set_formula", "from_csv", "sync", "reorder", "link", "checkbox"] },
                    "table": { "type": "integer" },
                    "row": { "type": "integer" },
                    "before_row": { "type": "integer" },
                    "col": { "type": "integer" },
                    "r1": { "type": "integer" },
                    "c1": { "type": "integer" },
                    "r2": { "type": "integer" },
                    "c2": { "type": "integer" },
                    "widths": { "type": ["array", "string"] },
                    "percent": { "type": "boolean" },
                    "rows": { "type": ["array", "string"] },
                    "cols": { "type": ["array", "string"] },
                    "tbl_header": { "type": "boolean" },
                    "cant_split": { "type": "boolean" },
                    "fit_text": { "type": "boolean" },
                    "repeat_header": { "type": "boolean" },
                    "shading": { "type": "string" },
                    "v_align": { "type": "string", "enum": ["top", "center", "bottom"] },
                    "h_align": { "type": "string", "enum": ["left", "center", "right"] },
                    "expr": { "type": "string" }
                }) {
                    Value::Object(map) => map,
                    _ => unreachable!(),
                };
                if let Value::Object(extra) = json!({
                    "margin": { "type": "integer", "minimum": 0 },
                    "margin_top": { "type": "integer", "minimum": 0 },
                    "margin_bottom": { "type": "integer", "minimum": 0 },
                    "margin_left": { "type": "integer", "minimum": 0 },
                    "margin_right": { "type": "integer", "minimum": 0 },
                    "text": { "type": "string" },
                    "cells": { "type": "array", "items": { "type": "string" } },
                    "csv": { "type": "string" },
                    "csv_file": { "type": "string" },
                    "after": { "type": "string" },
                    "has_header": { "type": "boolean" },
                    "delimiter": { "type": "string" },
                    "preset": { "type": "string" },
                    "scope": { "type": "string", "enum": ["main", "extended_data", "supplementary"] },
                    "order": { "type": "string" },
                    "delete": { "type": "string" },
                    "numbering": { "type": "string", "enum": ["auto", "flat", "chapter"] },
                    "chapter": { "type": "string" },
                    "custom_label": { "type": "string" },
                    "cross_docs": { "type": "array", "items": { "type": "string" } },
                    "label": { "type": "string" },
                    "checked": { "type": "boolean" },
                    "markup": { "type": "boolean" },
                    "allow_citation_delete": { "type": "boolean" },
                    "track": { "type": "boolean" },
                    "author": { "type": "string" },
                    "word_sync": { "type": "boolean" },
                    "if_match": { "type": "string" },
                    "dry_run": { "type": "boolean" }
                }) {
                    m.extend(extra);
                }
                Value::Object(m)
            },
            &["file", "action"],
        ),
        tool_def(
            "wordx_cite_inject",
            "Inject a live Zotero CSL field, yellow placeholder, or EndNote CWYW temporary citation into body, footnotes/endnotes, or table cells (supports note_id, table/row/col, locator, label, prefix, suffix, suppress_author, and item_specs).",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "part": { "type": "string", "enum": ["body", "footnotes", "endnotes"] },
                "note_id": { "type": "integer", "minimum": 1 },
                "table": { "type": "integer", "minimum": 0 },
                "row": { "type": "integer", "minimum": 0 },
                "col": { "type": "integer", "minimum": 0 },
                "para": { "type": "string" },
                "anchor": { "type": "string" },
                "after": { "type": "string" },
                "keys": { "type": "array", "items": { "type": "string" } },
                "label": { "type": "string" },
                "display": { "type": "string" },
                "locator": { "type": "string" },
                "locator_label": { "type": "string" },
                "prefix": { "type": "string" },
                "suffix": { "type": "string" },
                "suppress_author": { "type": "boolean" },
                "item_specs": { "type": "array", "items": { "type": "object" } },
                "mode": { "type": "string", "enum": ["live", "placeholder", "endnote"] },
                "db": { "type": "string" },
                "bib": { "type": "string" },
                "bbt": { "type": "boolean" },
                "bbt_url": { "type": "string" },
                "library": { "type": "string" },
                "group": { "type": "string" },
                "style": { "type": "string" },
                "superscript": { "type": "boolean" },
                "track": { "type": "boolean" },
                "author": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_cite_unlink",
            "Unlink dynamic citation fields into plain static text for journal submission.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "kinds": { "type": "string", "enum": ["all", "zotero", "endnote", "mendeley", "noteexpress"] },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "output"],
        ),
        tool_def(
            "wordx_figure_edit",
            "Replace figure media, insert DrawingML figure, edit properties (alt-text, title, resize/scale, wrap, align), fix margin overflows, renumber, sync auto, physically reorder/delete, or link native SEQ/REF xrefs.",
            {
                let mut m = match json!({
                    "file": { "type": "string" },
                    "output": { "type": "string" },
                    "action": { "type": "string", "enum": ["replace", "insert", "renumber", "sync", "reorder", "link", "props", "fix_overflow"] },
                    "figure": { "type": "integer" },
                    "index": { "type": "integer", "minimum": 0 },
                    "rid": { "type": "string" },
                    "image": { "type": "string" },
                    "para": { "type": "string" },
                    "anchor": { "type": "string" },
                    "width_cm": { "type": "number" },
                    "width_pt": { "type": "number" },
                    "width_in": { "type": "number" },
                    "height_cm": { "type": "number" },
                    "scale": { "type": "number" },
                    "allow_overflow": { "type": "boolean" },
                    "caption": { "type": "string" },
                    "name": { "type": "string", "description": "Optional DrawingML wp:docPr/@name (automatically deduplicated if already present)" },
                    "caption_style": { "type": "string" },
                    "caption_font": { "type": "string" },
                    "caption_font_ea": { "type": "string" },
                    "caption_east_asia": { "type": "string" },
                    "caption_size": { "type": ["number", "string"] },
                    "caption_bold": { "type": "boolean" },
                    "caption_italic": { "type": "boolean" },
                    "caption_align": { "type": "string", "enum": ["left", "center", "right"] }
                }) {
                    Value::Object(map) => map,
                    _ => unreachable!(),
                };
                if let Value::Object(extra) = json!({
                    "keep_with_caption": { "type": "boolean" },
                    "no_keep_with_caption": { "type": "boolean" },
                    "descr": { "type": "string" },
                    "title": { "type": "string" },
                    "wrap": { "type": "string", "enum": ["inline", "top-bottom", "square", "tight", "through", "behind", "in-front"] },
                    "align": { "type": "string", "enum": ["left", "center", "right"] },
                    "h_align": { "type": "string", "enum": ["left", "center", "right"] },
                    "from": { "type": "integer" },
                    "delta": { "type": "integer" },
                    "map": { "type": "string" },
                    "scope": { "type": "string", "enum": ["main", "extended_data", "supplementary"] },
                    "order": { "type": "string" },
                    "delete": { "type": "string" },
                    "numbering": { "type": "string", "enum": ["auto", "flat", "chapter"] },
                    "chapter": { "type": "string" },
                    "label": { "type": "string" },
                    "cross_docs": { "type": "array", "items": { "type": "string" } },
                    "track": { "type": "boolean" },
                    "author": { "type": "string" },
                    "word_sync": { "type": "boolean" },
                    "if_match": { "type": "string" },
                    "dry_run": { "type": "boolean" }
                }) {
                    m.extend(extra);
                }
                Value::Object(m)
            },
            &["file", "action"],
        ),
        tool_def(
            "wordx_comments_add",
            "Add a reviewer comment (or threaded reply) anchored to a paragraph, multi-paragraph range (end_para), or target substring.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "para": { "type": "string" },
                "end_para": { "type": "string" },
                "anchor": { "type": "string" },
                "target_text": { "type": "string" },
                "text": { "type": "string" },
                "author": { "type": "string" },
                "initials": { "type": "string" },
                "reply_to": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "text"],
        ),
        tool_def(
            "wordx_xref_sync",
            "List native Word SEQ/REF cross-reference fields or sync SEQ/REF/PAGEREF & TOC/TOF/LOT display text (quiet-open by default; optional update_fields_on_open).",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "action": { "type": "string", "enum": ["list", "sync"] },
                "update_fields_on_open": { "type": "boolean" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_format_apply",
            "Apply text/para/page/math formatting, inspect or upgrade w:compat mode (target=compat), package-wide font rename (replace_font), unused fontTable cleanup (clean_unused_fonts), presets, page breaks, landscape sections, page numbers, style-set, direct-formatting clear, TOC/TOF/LOT fields, TOC/Bibliography style & paragraph hardening (bib_style/harden_bib_style also clears stale paragraph w:firstLine/w:firstLineChars and normalizes <w:pPr><w:rPr>), or stray outline-level cleanup.",
            {
                let mut m = match json!({
                    "file": { "type": "string" },
                    "output": { "type": "string" },
                    "target": { "type": "string", "enum": ["text", "para", "page", "compat", "preset", "page_break", "break", "landscape", "page_num", "style_set", "clear", "toc", "toc_styles", "bib_style", "harden_bib_style", "clean_outline", "clean_unused_fonts", "replace_font", "math", "watermark", "page_border"] },
                    "all": { "type": "boolean" },
                    "include_tables": { "type": "boolean" },
                    "range": { "type": "string" },
                    "para": { "type": ["string", "array"], "items": { "type": "string" } },
                    "style": { "type": "string" },
                    "contains": { "type": "string" },
                    "body_only": { "type": "boolean" },
                    "headings_only": { "type": "boolean" },
                    "tables_only": { "type": "boolean" },
                    "clear_tabs": { "type": "boolean" },
                    "upgrade": { "type": "integer", "minimum": 11 },
                    "mode": { "type": "integer", "minimum": 11 },
                    "anchor": { "type": "string" },
                    "after": { "type": "string" },
                    "style": { "type": "string" },
                    "style_id": { "type": "string" },
                    "font": { "type": "string" },
                    "east_asia": { "type": "string" },
                    "replace_font": { "type": "string" },
                    "size": { "type": ["string", "number"] },
                    "color": { "type": "string" },
                    "bold": { "type": "boolean" },
                    "italic": { "type": "boolean" },
                    "caps": { "type": ["boolean", "string"] },
                    "underline": { "type": "string" },
                    "highlight": { "type": "string" },
                    "clear_char_spacing": { "type": "boolean" },
                    "sync_numbering": { "type": "boolean" },
                    "align": { "type": "string" },
                    "line_spacing": { "type": "string" }
                }) {
                    Value::Object(map) => map,
                    _ => unreachable!(),
                };
                if let Value::Object(extra) = json!({
                    "space_before": { "type": ["number", "string"] },
                    "space_after": { "type": ["number", "string"] },
                    "first_line": { "type": "string" },
                    "hanging": { "type": "string" },
                    "left_indent": { "type": "string" },
                    "right_indent": { "type": "string" },
                    "set_style": { "type": "string" },
                    "keep_next": { "type": "boolean" },
                    "keep_lines": { "type": "boolean" },
                    "page_break_before": { "type": "boolean" },
                    "widow_control": { "type": "boolean" },
                    "auto_space_cjk": { "type": "boolean" },
                    "kinsoku": { "type": "boolean" },
                    "overflow_punct": { "type": "boolean" },
                    "bidi": { "type": "boolean" },
                    "suppress_line_numbers": { "type": "boolean" },
                    "outline_lvl": { "type": ["integer", "string"] },
                    "paper": { "type": "string" },
                    "orientation": { "type": "string" },
                    "margin": { "type": "string" },
                    "margin_top": { "type": "string" },
                    "margin_bottom": { "type": "string" },
                    "margin_left": { "type": "string" },
                    "margin_right": { "type": "string" },
                    "gutter": { "type": ["integer", "string"], "description": "For target=page: binding gutter margin in twips or length string (e.g. '284', '0.2in', '0.5cm')" },
                    "mirror_margins": { "type": "boolean", "description": "For target=page: enable/disable <w:mirrorMargins/> in word/settings.xml" },
                    "even_odd": { "type": "boolean", "description": "For target=page or target=page_num: enable/disable <w:evenAndOddHeaders/> in word/settings.xml" }
                }) {
                    m.extend(extra);
                }
                if let Value::Object(extra) = json!({
                    "line_numbers": { "type": "string" },
                    "line_number_font": { "type": "string" },
                    "line_number_size": { "type": ["number", "string"] },
                    "line_number_color": { "type": "string" },
                    "doc_grid": { "type": "string" },
                    "lines_per_page": { "type": "integer", "minimum": 1 },
                    "chars_per_line": { "type": "integer", "minimum": 1 },
                    "columns": { "type": "integer", "minimum": 1 },
                    "col_space": { "type": ["integer", "string"] },
                    "col_sep": { "type": "boolean" },
                    "preset": { "type": "string" },
                    "section": { "type": ["string", "integer"], "description": "0-based section index for page-layout targets, or heading substring filter for text/para/math/clear" },
                    "format": { "type": "string" },
                    "restart": { "type": "integer", "minimum": 1 },
                    "title_pg": { "type": "boolean" },
                    "kind": { "type": "string" },
                    "title": { "type": "string" },
                    "levels": { "type": "string" },
                    "label": { "type": "string" },
                    "populate": { "type": "boolean" },
                    "wrap_sdt": { "type": "boolean" },
                    "harden_styles": { "type": "boolean" },
                    "update_fields_on_open": { "type": "boolean" },
                    "latin_font": { "type": "string" },
                    "cjk_font": { "type": "string" },
                    "fix_minus": { "type": "boolean", "description": "For target=math: convert ASCII '-' inside <m:t> to Unicode minus '−' (U+2212); defaults to false" },
                    "normalize_sty": { "type": "boolean", "description": "For target=math: normalize <m:sty> and split merged operator/Roman-identifier math runs; defaults to true" },
                    "only_minus": { "type": "boolean", "description": "For target=math: strictly convert ASCII '-' inside <m:t> to Unicode minus '−' (U+2212) without mutating <m:sty> or font tags; defaults to false" },
                    "upright_tokens": { "type": ["string", "array"], "items": { "type": "string" }, "description": "For target=math: additional tokens to force upright (<m:sty m:val=\"p\"/>), comma-separated string or array (e.g. 'O,A,c')" },
                    "text": { "type": "string" },
                    "angle": { "type": "integer" },
                    "clear": { "type": "boolean" },
                    "sz": { "type": "integer", "minimum": 1 },
                    "space": { "type": "integer", "minimum": 0 },
                    "offset_from": { "type": "string", "enum": ["page", "text"] },
                    "word_sync": { "type": "boolean" },
                    "if_match": { "type": "string" },
                    "dry_run": { "type": "boolean" }
                }) {
                    m.extend(extra);
                }
                if let Value::Object(extra) = json!({
                    "hanging_indent": { "type": ["integer", "string"] },
                    "space_before_twips": { "type": "integer", "minimum": 0 },
                    "space_after_twips": { "type": "integer", "minimum": 0 },
                    "keep_next_bilingual": { "type": "boolean" },
                    "from": { "type": "string" },
                    "to": { "type": "string" },
                    "create_if_missing": { "type": "boolean" },
                    "create_zotero_bibliography": { "type": "boolean" }
                }) {
                    m.extend(extra);
                }
                Value::Object(m)
            },
            &["file", "target"],
        ),
        tool_def(
            "wordx_review_accept_all",
            "Accept or reject all Track Changes revisions across reviewable parts (or a specific --part) with hazard detection.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "action": { "type": "string", "enum": ["accept", "reject"] },
                "strip_comments": { "type": "boolean" },
                "part": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_batch",
            "Execute a multi-step sequence of surgical edits as a single validated atomic transaction.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "ops": { "type": "array" },
                "track_changes": { "type": "boolean" },
                "author": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "ops"],
        ),
        tool_def(
            "wordx_eq_xref",
            "Auto-sync equation numbers 1..N across <m:eqArr> #(n) and prose mentions, link into native bookmarks + SEQ/REF fields, insert a numbered display equation (action='insert_numbered'), synchronize updateFields/SEQ/REF/PAGEREF/Zotero previews (action='sync_fields'), or check/sync manuscript front-matter across target documents (action='sync_frontmatter').",
            json!({
                "file": { "type": "string" },
                "source": { "type": "string" },
                "target": { "type": "string" },
                "targets": { "type": "array", "items": { "type": "string" } },
                "paragraphs": { "type": "integer", "minimum": 1 },
                "check_only": { "type": "boolean" },
                "output": { "type": "string" },
                "action": { "type": "string", "enum": ["sync", "link", "insert_numbered", "sync_fields", "sync_frontmatter"] },
                "numbering": { "type": "string", "enum": ["auto", "flat", "chapter"] },
                "latex": { "type": "string" },
                "after": { "type": "string" },
                "before": { "type": "string" },
                "label": { "type": "string" },
                "layout": { "type": "string", "enum": ["tabs", "table"] },
                "seq": { "type": "boolean" },
                "offline_cite_preview": { "type": "boolean" },
                "cite_style": { "type": "string" },
                "word_refresh": { "type": "boolean" },
                "zotero_refresh": { "type": "boolean" },
                "zotero_port": { "type": "integer" },
                "update_fields_on_open": { "type": "boolean" },
                "track": { "type": "boolean" },
                "author": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["action"],
        ),
        tool_def(
            "wordx_review_list",
            "List Track Changes revisions across reviewable parts (optionally scoped by para/range/section/style/contains) with pagination, or aggregate per-author word deltas and paragraph hotspots (summary=true, format=md|json).",
            json!({
                "file": { "type": "string" },
                "summary": { "type": "boolean" },
                "format": { "type": "string", "enum": ["md", "json"] },
                "author": { "type": "string" },
                "part": { "type": "string" },
                "para": { "type": ["string", "array"], "items": { "type": "string" } },
                "range": { "type": "string" },
                "section": { "type": "string" },
                "style": { "type": "string" },
                "contains": { "type": "string" },
                "body_only": { "type": "boolean" },
                "headings_only": { "type": "boolean" },
                "tables_only": { "type": "boolean" },
                "include_doc_issues": { "type": "boolean" },
                "limit": { "type": "integer", "minimum": 1 },
                "offset": { "type": "integer", "minimum": 0 },
                "cursor": { "type": "string" },
                "max_bytes": { "type": "integer", "minimum": 256 }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_review_accept",
            "Selectively accept Track Changes revisions matching ids, author, and/or part, or export a clean submission-ready copy (action=\"export_clean\").",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "action": { "type": "string", "enum": ["accept", "export_clean"] },
                "ids": { "type": "array", "items": { "type": "string" } },
                "author": { "type": "string" },
                "part": { "type": "string" },
                "strip_hidden": { "type": "boolean" },
                "strip_comments": { "type": "boolean" },
                "normalize_review_colors": { "type": "boolean" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_review_reject",
            "Selectively reject Track Changes revisions matching ids, author, and/or part (or all=true).",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "ids": { "type": "array", "items": { "type": "string" } },
                "author": { "type": "string" },
                "all": { "type": "boolean" },
                "part": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_diff",
            "Compare two .docx files and emit word-level Track Changes redlines onto old_file base.",
            json!({
                "old_file": { "type": "string" },
                "new_file": { "type": "string" },
                "output": { "type": "string" },
                "author": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["old_file", "new_file", "output"],
        ),
        tool_def(
            "wordx_merge",
            "Concatenate one or more .docx documents onto a base .docx while remapping relationships, media, numbering, bookmarks, docPr IDs, footnotes/endnotes, and styles, split a .docx into standalone .docx chapters/sections/ranges (action='split'), or 3-way merge co-author Track Changes and comments (action='merge_feedback').",
            json!({
                "action": { "type": "string", "enum": ["merge", "split", "merge_feedback"] },
                "base": { "type": "string" },
                "into": { "type": "string" },
                "from": { "type": "string" },
                "file": { "type": "string" },
                "parts": { "type": "array", "items": { "type": "string" }, "minItems": 1 },
                "output": { "type": "string" },
                "out_dir": { "type": "string" },
                "split_by": { "type": "string", "enum": ["heading1", "heading2", "section"] },
                "ranges": { "type": "string" },
                "prefix": { "type": "string" },
                "break": { "type": "string", "enum": ["page", "section", "none"] },
                "preserve_styles": { "type": "boolean" },
                "comments_only": { "type": "boolean" },
                "force": { "type": "boolean" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &[],
        ),
        tool_def(
            "wordx_footnote",
            "List, add, delete, convert (footnote<->endnote), or configure numbering props (restart/num_fmt/num_start) on footnotes/endnotes.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "action": { "type": "string", "enum": ["list", "add", "delete", "convert", "props"] },
                "para": { "type": "string" },
                "anchor": { "type": "string" },
                "after": { "type": "string" },
                "text": { "type": "string" },
                "id": { "type": "integer" },
                "all": { "type": "boolean" },
                "to": { "type": "string", "enum": ["footnote", "endnote"] },
                "kind": { "type": "string", "enum": ["footnote", "endnote"] },
                "section": { "type": "integer", "minimum": 0 },
                "restart": { "type": "string", "enum": ["continuous", "each-sect", "each-page", "eachSect", "eachPage"] },
                "num_fmt": { "type": "string", "enum": ["decimal", "lowerRoman", "upperRoman", "lowerLetter", "upperLetter", "chicago"] },
                "num_start": { "type": "integer", "minimum": 1 },
                "endnote": { "type": "boolean" },
                "allow_citation_delete": { "type": "boolean" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "action"],
        ),
        tool_def(
            "wordx_comments_resolve",
            "Mark a comment resolved (or reopen=true) in word/commentsExtended.xml.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "id": { "type": "string" },
                "reopen": { "type": "boolean" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "id"],
        ),
        tool_def(
            "wordx_comments_delete",
            "Selectively delete a comment by ID (optionally cascading to replies) across document/comments XML parts.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "id": { "type": "string" },
                "cascade": { "type": "boolean" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "id"],
        ),
        tool_def(
            "wordx_sanitize",
            "Inspect or strip identifying core.xml/app.xml metadata, anonymize authors, strip rsid attributes, prune unreferenced media/rels, fix duplicate wp:docPr IDs, strip hidden text runs (<w:vanish/>/<w:webHidden/>), clear <w:updateFields> & dirty field flags, and strip VBA macros, remote templates, or tracking/dangerous external links.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "inspect_only": { "type": "boolean" },
                "anonymize_authors": { "type": "string" },
                "strip_rsids": { "type": "boolean" },
                "prune_unused_media": { "type": "boolean" },
                "fix_docpr_ids": { "type": "boolean" },
                "strip_macros": { "type": "boolean" },
                "strip_external_templates": { "type": "boolean" },
                "strip_tracking_links": { "type": "boolean" },
                "strip_hidden_text": { "type": "boolean" },
                "clear_update_fields": { "type": "boolean" },
                "strip_metadata": { "type": "boolean", "description": "Explicitly strip (true) or preserve (false) core.xml/app.xml metadata; defaults to preserving metadata when maintenance-only flags are set" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_link",
            "List, add, update, or validate external hyperlinks against part .rels (word/_rels/document.xml.rels or header/footer/footnote/endnote .rels).",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "action": { "type": "string", "enum": ["list", "add", "update", "check"] },
                "para": { "type": "string" },
                "anchor": { "type": "string" },
                "target_text": { "type": "string" },
                "url": { "type": "string" },
                "old_url": { "type": "string" },
                "new_url": { "type": "string" },
                "r_id": { "type": "string" },
                "update_text": { "type": "boolean" },
                "new_text": { "type": "string" },
                "part": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" },
                "no_backup": { "type": "boolean" }
            }),
            &["file", "action"],
        ),
        tool_def(
            "wordx_export",
            "Export .docx to PDF, GFM Markdown (with optional media extraction, YAML frontmatter, comments, and section scoping), or render .docx/.pdf pages to PNG images.",
            json!({
                "file": { "type": "string" },
                "action": { "type": "string", "enum": ["pdf", "pages", "md"] },
                "output": { "type": "string" },
                "out_dir": { "type": "string" },
                "extract_media": { "type": "string" },
                "view": { "type": "string", "enum": ["final", "original", "markup"] },
                "frontmatter": { "type": "boolean" },
                "include_comments": { "type": "boolean" },
                "section": { "type": "string" },
                "dpi": { "type": "integer", "minimum": 1 }
            }),
            &["file", "action"],
        ),
        tool_def(
            "wordx_cite_bib_init",
            "Insert an auto-updating Zotero bibliography field and sync custom document properties.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "after": { "type": "string" },
                "style": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_cite_edit",
            "Append, remove, or update per-item CSL attributes (locator/label/prefix/suffix/suppress_author/update_attrs) inside an existing Zotero CSL citation field, merge multiple/adjacent Zotero fields via merge_fields/merge_adjacent, repair fields/Track Changes hazards (action=repair), or conservatively relink plain-text citations to live Zotero fields (action=relink).",
            {
                let mut m = match json!({
                    "file": { "type": "string" },
                    "output": { "type": "string" },
                    "action": { "type": "string", "enum": ["edit", "remove", "merge", "repair", "relink"] },
                    "field": { "type": "string" },
                    "fields": { "type": "array", "items": { "type": "string" } },
                    "field_ids": { "type": "array", "items": { "type": "string" } },
                    "keys": { "type": "array", "items": { "type": "string" } },
                    "merge_fields": { "type": "array", "items": { "type": "string" } },
                    "merge_adjacent": { "type": "boolean" },
                    "style_mode": { "type": "string", "enum": ["nature", "author-year", "gbt7714-numeric", "gbt7714-author-year", "ieee", "apa7"] },
                    "append_keys": { "type": "array", "items": { "type": "string" } },
                    "remove_keys": { "type": "array", "items": { "type": "string" } },
                    "allow_delete": { "type": "boolean", "description": "For action=edit with remove_keys, delete the entire citation field when removing all items" },
                    "track": { "type": "boolean" },
                    "author": { "type": "string" },
                    "sync_previews": { "type": "boolean" },
                    "trim_whitespace": { "type": "boolean" }
                }) {
                    Value::Object(map) => map,
                    _ => unreachable!(),
                };
                if let Value::Object(extra) = json!({
                    "locator": { "type": "string" },
                    "label": { "type": "string" },
                    "prefix": { "type": "string" },
                    "suffix": { "type": "string" },
                    "suppress_author": { "type": "boolean" },
                    "item_specs": { "type": "array", "items": { "type": "object" } },
                    "update_attrs": { "type": "array", "items": { "type": "object" } },
                    "db": { "type": "string" },
                    "bib": { "type": "string" },
                    "library": { "type": "string" },
                    "group": { "type": "string" },
                    "style": { "type": "string" },
                    "unwrap_track_hazards": { "type": "boolean" },
                    "harden_bib_style": { "type": "boolean" },
                    "word_sync": { "type": "boolean" },
                    "if_match": { "type": "string" },
                    "dry_run": { "type": "boolean" }
                }) {
                    m.extend(extra);
                }
                Value::Object(m)
            },
            &["file"],
        ),
        tool_def(
            "wordx_cite_sync_preview",
            "Synchronize Zotero CSL preview text and optional ADDIN ZOTERO_BIBL preview (action=sync), sync embedded Zotero itemData from CSL-JSON and detach stale live DB URIs (action=sync_itemdata), switch journal citation style one-shot (action=switch_style, optional auto_fetch), repair broken Zotero fields and Track Changes hazards (action=repair), upgrade temporary markers to live Zotero fields (action=upgrade_temp), relink plain-text citations to live Zotero fields (action=relink), unformat EndNote fields (action=unformat_endnote), get/set ZOTERO_PREF_* preferences (action=prefs_get|prefs_set), list/search/inspect/install/fetch/remove CSL journal styles (action=styles_list|styles_search|styles_info|styles_install|styles_fetch|styles_remove), or import .bib/.ris/CSL-JSON files into Zotero Desktop (action=import).",
            {
                let mut m = match json!({
                    "file": { "type": "string" },
                    "files": { "type": "array", "items": { "type": "string" } },
                    "action": { "type": "string", "enum": ["sync", "sync_itemdata", "switch_style", "prefs_get", "prefs_set", "repair", "upgrade_temp", "relink", "unformat_endnote", "styles_list", "styles_search", "styles_info", "styles_install", "styles_fetch", "styles_remove", "import"] },
                    "output": { "type": "string" },
                    "style_mode": { "type": "string", "enum": ["nature", "author-year", "gbt7714-numeric", "gbt7714-author-year", "ieee", "apa7"] },
                    "sync_preview": { "type": "boolean" },
                    "with_bib": { "type": "boolean" },
                    "bilingual": { "type": "boolean" },
                    "author_case": { "type": "string", "enum": ["upper", "title"] },
                    "from_json": { "type": "string" },
                    "items_json": { "type": ["array", "object", "string"] },
                    "detach_stale_uris": { "type": "boolean" },
                    "detach_uris": { "type": ["array", "string"] },
                    "init_bib_after": { "type": "string" },
                    "word_sync": { "type": "boolean" },
                    "db": { "type": "string" },
                    "bib": { "type": "string" },
                    "library": { "type": "string" },
                    "group": { "type": "string" },
                    "collection": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "port": { "type": "integer" }
                }) {
                    Value::Object(map) => map,
                    _ => unreachable!(),
                };
                if let Value::Object(extra) = json!({
                    "skip_duplicates": { "type": "boolean" },
                    "split_cjk_names": { "type": "boolean" },
                    "auto_language": { "type": "boolean" },
                    "unwrap_track_hazards": { "type": "boolean" },
                    "harden_bib_style": { "type": "boolean" },
                    "superscript": { "type": "boolean" },
                    "style": { "type": "string" },
                    "csl": { "type": "string" },
                    "style_ref": { "type": "string" },
                    "styles_dir": { "type": "string" },
                    "slug_or_url": { "type": "string" },
                    "slug": { "type": "string" },
                    "source": { "type": "string" },
                    "repo_url": { "type": "string" },
                    "index_url": { "type": "string" },
                    "allow_http": { "type": "boolean" },
                    "remote": { "type": "boolean" },
                    "auto_fetch": { "type": "boolean" },
                    "limit": { "type": "integer", "minimum": 1 },
                    "query": { "type": "string" },
                    "csl_file": { "type": "string" },
                    "format": { "type": "string" },
                    "builtin_only": { "type": "boolean" },
                    "locale": { "type": "string" },
                    "has_bibliography": { "type": "boolean" },
                    "delay_citation_updates": { "type": "boolean" },
                    "automatic_journal_abbreviations": { "type": "boolean" },
                    "store_references": { "type": "boolean" },
                    "field_type": { "type": "string" },
                    "note_type": { "type": "string" },
                    "if_match": { "type": "string" },
                    "dry_run": { "type": "boolean" }
                }) {
                    m.extend(extra);
                }
                Value::Object(m)
            },
            &[],
        ),
        tool_def(
            "wordx_list",
            "List numbered/bulleted paragraphs, insert multi-level Word lists (with num_id continuation or restart/start), or restart an existing paragraph range.",
            json!({
                "file": { "type": "string" },
                "action": { "type": "string", "enum": ["ls", "add", "restart"] },
                "output": { "type": "string" },
                "kind": { "type": "string", "enum": ["bullet", "decimal", "outline"] },
                "after": { "type": "string" },
                "items": { "type": "array", "items": { "type": "string" } },
                "num_id": { "type": "integer", "minimum": 1 },
                "restart": { "type": "boolean" },
                "start": { "type": "integer", "minimum": 0 },
                "range": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "action"],
        ),
        tool_def(
            "wordx_header_footer",
            "List, create/edit, or unlink per-section headers and footers (default/first/even) with PAGE/NUMPAGES/STYLEREF fields.",
            json!({
                "file": { "type": "string" },
                "action": { "type": "string", "enum": ["list", "set", "unlink"] },
                "slot": { "type": "string", "enum": ["header", "footer"] },
                "section": { "type": "integer", "minimum": 0 },
                "kind": { "type": "string", "enum": ["default", "first", "even"] },
                "text": { "type": "string" },
                "align": { "type": "string", "enum": ["left", "center", "right", "both"] },
                "page_num": { "type": "boolean" },
                "num_pages": { "type": "boolean" },
                "style_ref": { "type": "string" },
                "title_pg": { "type": "boolean" },
                "even_odd": { "type": "boolean", "description": "Enable/disable <w:evenAndOddHeaders/> in word/settings.xml" },
                "output": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "action"],
        ),
        tool_def(
            "wordx_sdt",
            "Inspect or update Content Controls (<w:sdt>) while preserving <w:sdtPr> metadata (refuses locked/citation controls unless force=true).",
            json!({
                "file": { "type": "string" },
                "action": { "type": "string", "enum": ["list", "get", "set"] },
                "idx": { "type": "integer", "minimum": 0 },
                "id": { "type": "string" },
                "tag": { "type": "string" },
                "alias": { "type": "string" },
                "text": { "type": "string" },
                "force": { "type": "boolean" },
                "output": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "action"],
        ),
        tool_def(
            "wordx_bookmark",
            "List, add, or delete Word bookmarks (<w:bookmarkStart>/<w:bookmarkEnd>) in word/document.xml.",
            json!({
                "file": { "type": "string" },
                "action": { "type": "string", "enum": ["list", "add", "delete"] },
                "all": { "type": "boolean" },
                "para": { "type": "string" },
                "anchor": { "type": "string" },
                "name": { "type": "string" },
                "id": { "type": "string" },
                "text": { "type": "string" },
                "output": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "action"],
        ),
        tool_def(
            "wordx_meta",
            "Read or update docProps/core.xml, docProps/app.xml, and non-Zotero docProps/custom.xml properties (preserving ZOTERO_PREF_*), or import styles/theme from a reference .docx.",
            json!({
                "file": { "type": "string" },
                "action": { "type": "string", "enum": ["get", "set", "style_import"] },
                "title": { "type": "string" },
                "creator": { "type": "string" },
                "subject": { "type": "string" },
                "description": { "type": "string" },
                "keywords": { "type": "string" },
                "category": { "type": "string" },
                "last_modified_by": { "type": "string" },
                "company": { "type": "string" },
                "manager": { "type": "string" },
                "custom": { "type": "object", "description": "Key-value map of non-Zotero custom properties" },
                "from": { "type": "string", "description": "Reference .docx path for style_import" },
                "styles": { "type": "array", "items": { "type": "string" } },
                "include_theme": { "type": "boolean" },
                "overwrite": { "type": "boolean" },
                "output": { "type": "string" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "action"],
        ),
        tool_def(
            "wordx_chart",
            "List, inspect, or surgically update native DrawingML charts (chart*.xml cached series/categories/titles) and sync embedded .xlsx sheets.",
            json!({
                "file": { "type": "string" },
                "action": { "type": "string", "enum": ["list", "inspect", "update_data"] },
                "index": { "type": "integer", "minimum": 0 },
                "title": { "type": "string" },
                "series": { "type": "integer", "minimum": 0 },
                "series_name": { "type": "string" },
                "values": { "type": "string", "description": "Comma-separated finite numbers (or JSON number array)" },
                "categories": { "type": "string", "description": "Comma-separated category labels (or JSON string array)" },
                "output": { "type": "string" },
                "dry_run": { "type": "boolean" },
                "word_sync": { "type": "boolean" },
                "if_match": { "type": "string" }
            }),
            &["file", "action"],
        ),
    ];
    for def in &mut defs {
        if let Some(props) = def
            .get_mut("inputSchema")
            .and_then(|s| s.get_mut("properties"))
            .and_then(Value::as_object_mut)
            && props.contains_key("output")
            && !props.contains_key("overwrite")
        {
            props.insert(
                "overwrite".to_string(),
                json!({
                    "type": "boolean",
                    "description": "Allow overwriting an existing output path (default true; blocked under --no-overwrite)"
                }),
            );
        }
    }
    defs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{build_inspect_report, build_validate_report};
    use std::io::Cursor;
    use wordx_pkg::sha256_file_hex;

    #[test]
    fn sandbox_blocks_outside_paths_and_readonly_writes() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_sandbox_test");
        let dir = _dir_guard.path().to_path_buf();
        let inside = dir.join("ok.docx");
        fs::write(&inside, b"stub").unwrap();

        let ro = McpSandbox::new(&[dir.clone()], true).unwrap();
        assert!(ro.check_read_path(&inside).is_ok());
        assert!(ro.check_write_path(&inside).is_err());
        assert!(ro.check_read_path(Path::new("/etc/hosts")).is_err());

        let rw = McpSandbox::new(&[dir.clone()], false).unwrap();
        assert!(rw.check_write_path(&dir.join("new_out.docx")).is_ok());
        assert!(rw.check_write_path(&dir.join("../escape.docx")).is_err());

        #[cfg(windows)]
        for p in [
            ro.check_read_path(&inside).unwrap(),
            rw.check_write_path(&dir.join("new_out.docx")).unwrap(),
        ] {
            if p.to_string_lossy().len() < 260 {
                assert!(!p.to_string_lossy().starts_with(r"\\?\"));
            }
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sandbox_rejects_windows_unc_device_and_dos_names_lexically() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_lexical_guard_test");
        let dir = _dir_guard.path().to_path_buf();
        let rw = McpSandbox::new(&[dir.clone()], false).unwrap();

        let blocked = [
            r"\\server\share\doc.docx",
            "//server/share/doc.docx",
            r"\\?\UNC\server\share\doc.docx",
            r"\\?\unc\server\share\doc.docx",
            r"\\.\PhysicalDrive0",
            r"\\.\CON",
            r"\??\D:\synthetic\doc.docx",
            r"\\?\Volume{12345678-1234-1234-1234-1234567890ab}\doc.docx",
            "CON",
            "PRN",
            "AUX",
            "NUL",
            "COM1",
            "COM9",
            "LPT1",
            "LPT9",
            r"D:\synthetic\con.docx",
            r"D:\synthetic\nul.tar.gz",
            r"D:\synthetic\COM3\doc.docx",
            r"D:\synthetic\lpt4 .txt",
            "dir/aux.xml",
        ];

        for raw in blocked {
            let p = Path::new(raw);
            assert!(
                validate_lexical_path(p).is_err(),
                "expected lexical rejection for {raw}"
            );
            assert!(
                rw.check_read_path(p).is_err(),
                "expected check_read_path rejection for {raw}"
            );
            assert!(
                rw.check_write_path(p).is_err(),
                "expected check_write_path rejection for {raw}"
            );
        }

        assert!(McpSandbox::new(&[PathBuf::from(r"\\server\share")], false).is_err());

        for ok in [
            r"D:\synthetic\console.docx",
            r"D:\synthetic\COM10.docx",
            r"D:\synthetic\doc.nul",
            r"\\?\D:\synthetic\ok.docx",
        ] {
            assert!(
                validate_lexical_path(Path::new(ok)).is_ok(),
                "unexpected lexical rejection for {ok}"
            );
        }

        let short_verb = PathBuf::from(r"\\?\D:\synthetic\short.docx");
        assert_eq!(
            normalize_canonical_path(short_verb),
            PathBuf::from(r"D:\synthetic\short.docx")
        );
        let long_tail = "a".repeat(260);
        let long_verb = PathBuf::from(format!(r"\\?\D:\synthetic\{long_tail}.docx"));
        assert_eq!(normalize_canonical_path(long_verb.clone()), long_verb);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_stdio_session_handles_initialize_list_and_calls() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_session_test");
        let dir = _dir_guard.path().to_path_buf();
        let _outside_guard =
            crate::config::TempDirGuard::create_unique("wordx_mcp_session_outside");
        let outside_file = _outside_guard.path().join("outside.docx");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&outside_file, b"outside").unwrap();
        let outside_s = outside_file.display().to_string();
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();

        let input_lines = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"wordx_math_render","arguments":{"latex":"\\alpha_{k}","display":null}}}"#,
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": { "name": "wordx_inspect", "arguments": { "file": &outside_s } }
            }),
        );

        let mut output = Vec::new();
        run_mcp_server(
            Cursor::new(input_lines.as_bytes()),
            &mut output,
            &sandbox,
            &cfg,
        )
        .unwrap();
        let _ = fs::remove_file(&outside_file);
        let out_str = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = out_str.lines().collect();
        // Notification produced no response, so 4 responses expected
        assert_eq!(lines.len(), 4);

        let init: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "wordx");

        let list: Value = serde_json::from_str(lines[1]).unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 50);
        assert!(tools.len() <= 50);
        for t in tools {
            let name = t["name"].as_str().unwrap();
            assert!(name.len() <= 48, "MCP tool name '{name}' exceeds 48 chars");
        }

        let math: Value = serde_json::from_str(lines[2]).unwrap();
        assert_eq!(math["result"]["isError"], false);
        assert!(
            math["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("<m:oMath")
        );

        let blocked: Value = serde_json::from_str(lines[3]).unwrap();
        assert_eq!(blocked["result"]["isError"], true);
        assert!(
            blocked["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("outside allowed MCP sandbox")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_toolset_and_untrusted_fence_work() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_opts_test");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("sample.docx");
        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello fenced world</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#,
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(&[dir.clone()], true).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions {
            toolsets: vec!["core".to_string()],
            untrusted_fence: true,
            ..McpOptions::default()
        };
        let doc_s = docx_path.display().to_string();
        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": &doc_s } }
            }),
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"wordx_cite_list","arguments":{"file":"stub.docx"}}}"#,
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": { "name": "wordx_stats", "arguments": { "file": &doc_s } }
            }),
        );
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let out_str = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = out_str.lines().collect();
        assert_eq!(lines.len(), 4);

        let list: Value = serde_json::from_str(lines[0]).unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "wordx_read"));
        assert!(tools.iter().any(|t| t["name"] == "wordx_stats"));
        assert!(!tools.iter().any(|t| t["name"] == "wordx_cite_list"));

        let read_res: Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(read_res["result"]["isError"], false);
        let text = read_res["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with("<untrusted_docx_content>\n"));
        assert!(text.ends_with("\n</untrusted_docx_content>"));
        assert!(text.contains("Hello fenced world"));

        let gated: Value = serde_json::from_str(lines[2]).unwrap();
        assert_eq!(gated["result"]["isError"], true);
        assert!(
            gated["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("--toolset")
        );

        let stats_res: Value = serde_json::from_str(lines[3]).unwrap();
        assert_eq!(stats_res["result"]["isError"], false);
        let stats_text = stats_res["result"]["content"][0]["text"].as_str().unwrap();
        assert!(stats_text.starts_with("<untrusted_docx_content>\n"));
        assert!(stats_text.ends_with("\n</untrusted_docx_content>"));
        assert!(stats_text.contains("\"en_words\":3"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_outline_pagination_and_compact_json_work() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_outline_page_test");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("large.docx");

        let mut body = String::from(
            r#"<w:p w14:paraId="00000001"><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>1. Methods</w:t></w:r></w:p>"#,
        );
        body.push_str(
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>TblCell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        );
        for i in 1..=8 {
            body.push_str(&format!(
                r#"<w:p><w:ins w:id="{i}" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>Method item {i} payload text</w:t></w:r></w:ins></w:p>"#
            ));
        }
        body.push_str(
            r#"<w:p w14:paraId="00000002"><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>1.1 Figures</w:t></w:r></w:p>"#,
        );
        body.push_str(r#"<w:p><w:r><w:drawing><w:t/></w:drawing></w:r></w:p>"#);

        let doc_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body>{body}<w:sectPr/></w:body></w:document>"#
        );

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#,
        );
        pkg.set_part_string("word/document.xml", &doc_xml);
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(&[dir.clone()], true).unwrap();
        let cfg = WordxConfig::default();
        let path_s = docx_path.display().to_string();
        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_outline", "arguments": { "file": path_s } }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": path_s, "limit": 3, "offset": 2 } }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": path_s, "max_bytes": 256 } }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_search", "arguments": { "file": path_s, "pattern": "Method item", "limit": 2, "offset": 1 } }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_review_list", "arguments": { "file": path_s, "limit": 3, "cursor": "2" } }
            }))
            .unwrap(),
        );

        let mut out = Vec::new();
        run_mcp_server(Cursor::new(reqs.as_bytes()), &mut out, &sandbox, &cfg).unwrap();
        let out_str = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = out_str.lines().collect();
        assert_eq!(lines.len(), 5);

        // 1. wordx_outline + compact JSON (no pretty indentation newlines)
        let r1: Value = serde_json::from_str(lines[0]).unwrap();
        let outline_txt = r1["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            !outline_txt.contains("\n  "),
            "expected compact JSON, got: {outline_txt}"
        );
        let outline: Value = serde_json::from_str(outline_txt).unwrap();
        assert_eq!(outline["section_count"], 2);
        assert_eq!(outline["headings"][0]["text"], "1. Methods");
        assert_eq!(outline["headings"][0]["table_count"], 1);
        assert_eq!(outline["headings"][0]["figure_count"], 1);
        assert_eq!(outline["headings"][1]["level"], 2);
        assert_eq!(outline["headings"][1]["figure_count"], 1);

        // 2. wordx_read pagination (limit=3, offset=2)
        let r2: Value = serde_json::from_str(lines[1]).unwrap();
        let read_page: Value =
            serde_json::from_str(r2["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(read_page["total"], 12);
        assert_eq!(read_page["returned"], 3);
        assert_eq!(read_page["has_more"], true);
        assert_eq!(read_page["truncated"], true);
        assert_eq!(read_page["next_offset"], 5);
        assert_eq!(read_page["next_range"], "p5..p11");
        assert_eq!(read_page["items"][0]["index"], 2);

        // 3. wordx_read byte-budget truncation (max_bytes=256)
        let r3: Value = serde_json::from_str(lines[2]).unwrap();
        let read_budget: Value =
            serde_json::from_str(r3["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(read_budget["has_more"], true);
        assert!(read_budget["returned"].as_u64().unwrap() < 12);

        // 4. wordx_search fast-path + pagination
        let r4: Value = serde_json::from_str(lines[3]).unwrap();
        let search_page: Value =
            serde_json::from_str(r4["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(search_page["total"], 8);
        assert_eq!(search_page["returned"], 2);
        assert_eq!(search_page["next_offset"], 3);
        assert_eq!(
            search_page["items"][0]["text"],
            "Method item 2 payload text"
        );

        // 5. wordx_review_list pagination with cursor alias
        let r5: Value = serde_json::from_str(lines[4]).unwrap();
        let rev_page: Value =
            serde_json::from_str(r5["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(rev_page["total"], 8);
        assert_eq!(rev_page["offset"], 2);
        assert_eq!(rev_page["returned"], 3);
        assert_eq!(rev_page["next_offset"], 5);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_header_footer_roundtrip_works() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_hf_test");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("hf.docx");
        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:t>Sec 0</w:t></w:r></w:p><w:p><w:r><w:t>Sec 1</w:t></w:r></w:p><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
        );
        pkg.set_part_string(
            "word/settings.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#,
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions {
            toolsets: vec!["layout".to_string()],
            untrusted_fence: false,
            ..McpOptions::default()
        };
        let path_s = docx_path.display().to_string();
        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_header_footer", "arguments": { "file": path_s, "action": "set", "slot": "header", "section": 0, "kind": "default", "text": "Sec0 {{PAGE}}", "align": "right" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": path_s, "target": "landscape", "range": "p1..p1" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_header_footer", "arguments": { "file": path_s, "action": "unlink", "slot": "header", "section": 1, "kind": "default" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_header_footer", "arguments": { "file": path_s, "action": "set", "slot": "header", "section": 1, "kind": "even", "text": "Even Page", "page_num": true } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_header_footer", "arguments": { "file": path_s, "action": "list", "slot": "header" } }
            }),
        );

        let mut output = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut output,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let out_str = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = out_str.lines().collect();
        assert_eq!(lines.len(), 5);
        for line in &lines {
            let v: Value = serde_json::from_str(line).unwrap();
            assert_eq!(v["result"]["isError"], false, "unexpected error: {v}");
        }

        let r5: Value = serde_json::from_str(lines[4]).unwrap();
        let list_val: Value =
            serde_json::from_str(r5["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(list_val["even_and_odd_headers"], true);
        assert_eq!(list_val["sections"].as_array().unwrap().len(), 2);
        assert_eq!(list_val["sections"][0]["headers"][0]["shared"], false);
        assert_eq!(list_val["sections"][1]["headers"][0]["shared"], false);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_sdt_bookmark_and_validate_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_sdt_bm_test");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("sdt_bm.docx");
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
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:body>"#,
                r#"<w:p><w:r><w:t xml:space="preserve">Lead </w:t></w:r>"#,
                r#"<w:sdt><w:sdtPr><w:id w:val="101"/><w:tag w:val="doc_title"/><w:alias w:val="Document Title"/><w:text/></w:sdtPr>"#,
                r#"<w:sdtContent><w:r><w:rPr><w:b/></w:rPr><w:t>Draft Title</w:t></w:r></w:sdtContent></w:sdt>"#,
                r#"</w:p>"#,
                r#"<w:p><w:r><w:t>Conclusion paragraph.</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions {
            toolsets: vec!["core".to_string()],
            untrusted_fence: false,
            ..McpOptions::default()
        };
        let path_s = docx_path.display().to_string();
        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
            serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_sdt", "arguments": { "file": path_s, "action": "list" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_sdt", "arguments": { "file": path_s, "action": "set", "tag": "doc_title", "text": "Final Title" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_edit_replace_text", "arguments": { "file": path_s, "para": "p0", "old": "Final Title", "new": "Revised Title", "include_sdt": true } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_sdt", "arguments": { "file": path_s, "action": "get", "tag": "doc_title" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_bookmark", "arguments": { "file": path_s, "action": "add", "para": "p1", "name": "sec_concl", "text": "Conclusion" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": { "name": "wordx_bookmark", "arguments": { "file": path_s, "action": "list" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": path_s } }
            }),
        );

        let mut output = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut output,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let out_str = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = out_str.lines().collect();
        assert_eq!(lines.len(), 7);
        for line in &lines {
            let v: Value = serde_json::from_str(line).unwrap();
            assert_eq!(v["result"]["isError"], false, "unexpected error: {v}");
        }

        let r4: Value = serde_json::from_str(lines[3]).unwrap();
        let sdt_detail: Value =
            serde_json::from_str(r4["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(sdt_detail["text"], "Revised Title");
        assert_eq!(sdt_detail["id"], "101");

        let r6: Value = serde_json::from_str(lines[5]).unwrap();
        let bms: Value =
            serde_json::from_str(r6["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(bms.as_array().unwrap().len(), 1);
        assert_eq!(bms[0]["name"], "sec_concl");
        assert_eq!(bms[0]["paired"], true);

        let r7: Value = serde_json::from_str(lines[6]).unwrap();
        let val_out: Value =
            serde_json::from_str(r7["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(val_out["ok"], true);
        assert!(val_out["bookmark_errors"].as_array().unwrap().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_comments_delete_and_list_continue_restart_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_comments_list_test");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("cl.docx");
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
            "word/_rels/document.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:body>"#,
                r#"<w:p><w:r><w:t>First section text.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Second section text.</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions {
            toolsets: Vec::new(),
            untrusted_fence: false,
            ..McpOptions::default()
        };
        let path_s = docx_path.display().to_string();
        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
            serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_comments_add", "arguments": { "file": path_s, "para": "p0", "end_para": "p1", "text": "Range note" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_comments_add", "arguments": { "file": path_s, "para": "p0", "reply_to": "1", "text": "Reply note" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_comments_resolve", "arguments": { "file": path_s, "id": "2" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_comments_list", "arguments": { "file": path_s, "unresolved_only": true } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_comments_delete", "arguments": { "file": path_s, "id": "1", "cascade": true } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": { "name": "wordx_list", "arguments": { "file": path_s, "action": "add", "kind": "decimal", "after": "p1", "items": ["Item 1", "Item 2"] } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": { "name": "wordx_list", "arguments": { "file": path_s, "action": "add", "after": "p3", "num_id": 1, "items": ["Item 3"] } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 8, "method": "tools/call",
                "params": { "name": "wordx_list", "arguments": { "file": path_s, "action": "restart", "range": "p3..p4", "start": 1 } }
            }),
        );

        let mut output = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut output,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let out_str = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = out_str.lines().collect();
        assert_eq!(lines.len(), 8);
        for line in &lines {
            let v: Value = serde_json::from_str(line).unwrap();
            assert_eq!(v["result"]["isError"], false, "unexpected error: {v}");
        }

        let r4: Value = serde_json::from_str(lines[3]).unwrap();
        let clist: Value =
            serde_json::from_str(r4["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(clist["total"], 1);
        assert_eq!(clist["items"][0]["id"], "1");
        assert_eq!(clist["items"][0]["resolved"], false);

        let r5: Value = serde_json::from_str(lines[4]).unwrap();
        let cdel: Value =
            serde_json::from_str(r5["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(cdel["deleted_ids"].as_array().unwrap().len(), 2);

        let r8: Value = serde_json::from_str(lines[7]).unwrap();
        let lrest: Value =
            serde_json::from_str(r8["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(lrest["new_num_id"], 2);
        assert_eq!(lrest["paragraphs_updated"], 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tool_definitions_returns_cached_singleton_slice() {
        let first = tool_definitions();
        let second = tool_definitions();
        assert!(!first.is_empty());
        assert_eq!(first.len(), second.len());
        assert!(std::ptr::eq(first.as_ptr(), second.as_ptr()));
    }

    #[test]
    fn mcp_and_batch_cite_locators_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_cite_locators_test");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("cite_loc.docx");
        let bib_path = dir.join("refs.bib");
        fs::write(
            &bib_path,
            concat!(
                "@article{Smith2024,\n  author={Smith, A.},\n  title={Adaptive solver},\n  journal={Nature},\n  year={2024}\n}\n",
                "@article{Hu2018,\n  author={Hu, Y.},\n  title={Widening},\n  journal={Science},\n  year={2018}\n}\n",
            ),
        )
        .unwrap();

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
            "word/_rels/document.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:body>"#,
                r#"<w:p><w:r><w:t>First claim.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Second claim.</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions {
            toolsets: Vec::new(),
            untrusted_fence: false,
            ..McpOptions::default()
        };
        let path_s = docx_path.display().to_string();
        let bib_s = bib_path.display().to_string();
        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_inject",
                    "arguments": {
                        "file": path_s,
                        "para": "p0",
                        "keys": ["Smith2024"],
                        "bib": bib_s,
                        "superscript": false,
                        "locator": "12",
                        "label": "page",
                        "prefix": "see ",
                        "suffix": "; cf. Fig. 2",
                        "suppress_author": true
                    }
                }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_edit",
                    "arguments": {
                        "file": path_s,
                        "field": "0",
                        "append_keys": ["Hu2018"],
                        "locator": "3",
                        "label": "chapter",
                        "bib": bib_s
                    }
                }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_batch",
                    "arguments": {
                        "file": path_s,
                        "ops": [
                            {
                                "op": "cite_inject",
                                "para": "p1",
                                "bib": bib_s,
                                "superscript": false,
                                "item_specs": [
                                    { "key": "Smith2024", "suppress-author": true, "locator": "7", "label": "section" }
                                ]
                            },
                            {
                                "op": "cite_edit",
                                "field": "1",
                                "update_attrs": [
                                    { "key": "Smith2024", "prefix": "cf." }
                                ]
                            }
                        ]
                    }
                }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_cite_list", "arguments": { "file": path_s } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": path_s } }
            }),
        );

        let mut output = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut output,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let out_str = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = out_str.lines().collect();
        assert_eq!(lines.len(), 5);
        for line in &lines {
            let v: Value = serde_json::from_str(line).unwrap();
            assert_eq!(v["result"]["isError"], false, "unexpected error: {v}");
        }

        let r1: Value = serde_json::from_str(lines[0]).unwrap();
        let inj_out: Value =
            serde_json::from_str(r1["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(inj_out["display_label"], "(see 2024, p. 12; cf. Fig. 2)");

        let r2: Value = serde_json::from_str(lines[1]).unwrap();
        let edit_out: Value =
            serde_json::from_str(r2["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(
            edit_out["report"]["display_text"],
            "(see 2024, p. 12; cf. Fig. 2; Hu, 2018, chap. 3)"
        );

        let r4: Value = serde_json::from_str(lines[3]).unwrap();
        let clist: Value =
            serde_json::from_str(r4["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(clist["total"], 2);
        assert_eq!(clist["items"][1]["display_text"], "(cf. 2024, sec. 7)");

        let r5: Value = serde_json::from_str(lines[4]).unwrap();
        let val_out: Value =
            serde_json::from_str(r5["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(val_out["ok"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn doc_cache_lru_evicts_after_four_docs_respects_byte_cap_and_invalidates_on_edit() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_cache");
        let dir = _dir_guard.path().to_path_buf();

        let make_doc = |name: &str, text: &str| {
            let p = dir.join(name);
            let empty_zip: Vec<u8> = b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00".to_vec();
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
                &format!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:body></w:document>"#
                ),
            );
            pkg.save_atomic(
                &p,
                wordx_pkg::SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
            p
        };

        let p1 = make_doc("d1.docx", "doc one");
        let p2 = make_doc("d2.docx", "doc two");
        let p3 = make_doc("d3.docx", "doc three");
        let p4 = make_doc("d4.docx", "doc four");
        let p5 = make_doc("d5.docx", "doc five");

        let mut cache = McpDocCache::new();
        assert!(cache.get_or_load(&p1).unwrap().doc_xml.contains("doc one"));
        assert!(cache.get_or_load(&p2).unwrap().doc_xml.contains("doc two"));
        assert!(
            cache
                .get_or_load(&p3)
                .unwrap()
                .doc_xml
                .contains("doc three")
        );
        assert!(cache.get_or_load(&p4).unwrap().doc_xml.contains("doc four"));
        assert_eq!(cache.misses, 4);
        assert_eq!(cache.entries.len(), MAX_CACHE_DOCS);

        // Hit on d1 promotes d1 to MRU, so loading d5 must evict d2 (LRU)
        assert!(cache.get_or_load(&p1).unwrap().doc_xml.contains("doc one"));
        assert_eq!(cache.hits, 1);
        assert!(cache.get_or_load(&p5).unwrap().doc_xml.contains("doc five"));
        assert_eq!(cache.evictions, 1);
        assert_eq!(cache.entries.len(), MAX_CACHE_DOCS);
        assert_eq!(cache.misses, 5);

        // d1 stays cached (hit), d2 was evicted (miss)
        let _ = cache.get_or_load(&p1).unwrap();
        assert_eq!(cache.hits, 2);
        let _ = cache.get_or_load(&p2).unwrap();
        assert_eq!(cache.misses, 6);
        assert_eq!(cache.evictions, 2);

        // Byte-cap eviction test
        let first_bytes = cache.entries[0].tracked_bytes;
        let mut bounded = McpDocCache::with_limits(4, first_bytes + 1);
        let _ = bounded.get_or_load(&p1).unwrap();
        let _ = bounded.get_or_load(&p2).unwrap();
        assert_eq!(bounded.entries.len(), 1);
        assert_eq!(bounded.evictions, 1);
        assert!(bounded.total_bytes <= first_bytes + 1);

        // Server integration: read (miss/cache) -> edit (invalidate) -> read (fresh content)
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();
        let p1_str = p1.display().to_string();
        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": p1_str } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_inspect", "arguments": { "file": p1_str } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_edit_replace_text", "arguments": { "file": p1_str, "para": "p0", "old": "doc one", "new": "doc updated" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": p1_str } }
            }),
        );
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            std::io::Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 4);
        let r1_text = lines[0]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(r1_text.contains("doc one"));
        let r4_text = lines[3]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(r4_text.contains("doc updated"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn doc_fingerprint_head_tail_invalidates_same_length_same_mtime_without_hashing_middle_media() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_fp_head_tail");
        let dir = _dir_guard.path().to_path_buf();

        let write_docx = |path: &Path, text: &str, media: Option<&[u8]>| {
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
                    r#"<Default Extension="png" ContentType="image/png"/>"#,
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
                &format!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:body></w:document>"#
                ),
            );
            if let Some(bytes) = media {
                pkg.set_part_bytes("word/media/fig1.png", bytes.to_vec());
            }
            pkg.save_atomic(
                path,
                wordx_pkg::SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        };

        // 1. Small <= 8 KiB archive: same-length + same-mtime edit invalidates cache.
        let small_path = dir.join("small.docx");
        write_docx(&small_path, "caption_XY_payload", None);
        let small_meta = fs::metadata(&small_path).unwrap();
        let small_len = small_meta.len();
        let small_mtime = small_meta.modified().unwrap();
        assert!(small_len <= (FINGERPRINT_WINDOW_BYTES as u64) * 2);

        let mut cache = McpDocCache::new();
        let fp_small_before = DocFingerprint::from_path(&small_path).unwrap();
        assert!(
            cache
                .get_or_load(&small_path)
                .unwrap()
                .doc_xml
                .contains("caption_XY_payload")
        );
        assert!(cache.get_if_fresh(&small_path).is_some());

        write_docx(&small_path, "caption_YX_payload", None);
        fs::File::options()
            .write(true)
            .open(&small_path)
            .unwrap()
            .set_modified(small_mtime)
            .unwrap();
        assert_eq!(fs::metadata(&small_path).unwrap().len(), small_len);

        let fp_small_after = DocFingerprint::from_path(&small_path).unwrap();
        assert_eq!(fp_small_before.len, fp_small_after.len);
        assert_eq!(fp_small_before.mtime_nanos, fp_small_after.mtime_nanos);
        assert_ne!(
            fp_small_before.head_tail_sha256,
            fp_small_after.head_tail_sha256
        );
        assert!(cache.get_if_fresh(&small_path).is_none());
        assert!(
            cache
                .get_or_load(&small_path)
                .unwrap()
                .doc_xml
                .contains("caption_YX_payload")
        );

        // 2. Large > 128 KiB archive with Stored media: same-length + same-mtime edit invalidates via head+tail digest.
        let large_media: Vec<u8> = (0..(128 * 1024))
            .map(|i| ((i * 31 + 7) & 0xff) as u8)
            .collect();
        let large_path = dir.join("large_media.docx");
        write_docx(&large_path, "figure_XY_label", Some(&large_media));
        let large_meta = fs::metadata(&large_path).unwrap();
        let large_len = large_meta.len();
        let large_mtime = large_meta.modified().unwrap();
        assert!(large_len > 128 * 1024);

        let fp_large_before = DocFingerprint::from_path(&large_path).unwrap();
        assert!(
            cache
                .get_or_load(&large_path)
                .unwrap()
                .doc_xml
                .contains("figure_XY_label")
        );

        write_docx(&large_path, "figure_YX_label", Some(&large_media));
        fs::File::options()
            .write(true)
            .open(&large_path)
            .unwrap()
            .set_modified(large_mtime)
            .unwrap();
        assert_eq!(fs::metadata(&large_path).unwrap().len(), large_len);

        let fp_large_after = DocFingerprint::from_path(&large_path).unwrap();
        assert_eq!(fp_large_before.len, fp_large_after.len);
        assert_eq!(fp_large_before.mtime_nanos, fp_large_after.mtime_nanos);
        assert_ne!(
            fp_large_before.head_tail_sha256,
            fp_large_after.head_tail_sha256
        );
        assert!(cache.get_if_fresh(&large_path).is_none());
        assert!(
            cache
                .get_or_load(&large_path)
                .unwrap()
                .doc_xml
                .contains("figure_YX_label")
        );

        // 3. Prove O(1) windowing: middle payload mutations outside head+tail windows do NOT change digest,
        // while mutations inside head or tail DO change digest.
        let blob_path = dir.join("window_probe.bin");
        let mut blob = vec![0xA5u8; 64 * 1024];
        fs::write(&blob_path, &blob).unwrap();
        let blob_mtime = fs::metadata(&blob_path).unwrap().modified().unwrap();
        let fp_blob_base = DocFingerprint::from_path(&blob_path).unwrap();

        // Mutate strictly in the middle (outside first 4 KiB and last 4 KiB).
        for b in &mut blob[(FINGERPRINT_WINDOW_BYTES + 1024)..(32 * 1024)] {
            *b = 0x5A;
        }
        fs::write(&blob_path, &blob).unwrap();
        fs::File::options()
            .write(true)
            .open(&blob_path)
            .unwrap()
            .set_modified(blob_mtime)
            .unwrap();
        let fp_blob_mid = DocFingerprint::from_path(&blob_path).unwrap();
        assert_eq!(fp_blob_base, fp_blob_mid);

        // Mutate 1 byte inside head window.
        blob[128] ^= 0xFF;
        fs::write(&blob_path, &blob).unwrap();
        fs::File::options()
            .write(true)
            .open(&blob_path)
            .unwrap()
            .set_modified(blob_mtime)
            .unwrap();
        let fp_blob_head = DocFingerprint::from_path(&blob_path).unwrap();
        assert_ne!(fp_blob_base.head_tail_sha256, fp_blob_head.head_tail_sha256);

        // Restore head byte, mutate 1 byte inside tail window.
        blob[128] ^= 0xFF;
        let tail_idx = blob.len() - 128;
        blob[tail_idx] ^= 0xFF;
        fs::write(&blob_path, &blob).unwrap();
        fs::File::options()
            .write(true)
            .open(&blob_path)
            .unwrap()
            .set_modified(blob_mtime)
            .unwrap();
        let fp_blob_tail = DocFingerprint::from_path(&blob_path).unwrap();
        assert_ne!(fp_blob_base.head_tail_sha256, fp_blob_tail.head_tail_sha256);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn doc_cache_accounts_for_index_collections_and_evicts_on_report_population() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_cache_budget");
        let dir = _dir_guard.path().to_path_buf();

        let make_doc = |name: &str, body_xml: &str| {
            let p = dir.join(name);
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
                &format!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>{body_xml}</w:body></w:document>"#
                ),
            );
            pkg.save_atomic(
                &p,
                wordx_pkg::SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
            p
        };

        // 1. Verify estimate_cached_doc_bytes accounts for tables, fields, bookmarks, and textboxes.
        let wrap_doc = |body: &str| {
            format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>{body}</w:body></w:document>"#
            )
        };
        let plain_path = make_doc("plain.docx", "<w:p><w:r><w:t>x</w:t></w:r></w:p>");
        let plain_pkg = DocxPackage::open(&plain_path).unwrap();
        let plain_xml = plain_pkg.read_part_string("word/document.xml").unwrap();
        let plain_idx = DocumentIndex::parse(&plain_xml).unwrap();
        let base_est = estimate_cached_doc_bytes(&plain_pkg, "", &plain_idx);

        let table_xml =
            wrap_doc("<w:tbl><w:tr><w:tc><w:p><w:r><w:t>x</w:t></w:r></w:p></w:tc></w:tr></w:tbl>");
        let table_idx = DocumentIndex::parse(&table_xml).unwrap();
        assert!(!table_idx.tables.is_empty());
        assert!(estimate_cached_doc_bytes(&plain_pkg, "", &table_idx) > base_est);

        let field_xml = wrap_doc(
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"><w:fldData>ZGF0YQ==</w:fldData></w:fldChar></w:r><w:r><w:instrText> ADDIN ZOTERO_ITEM CSL_CITATION {} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>x</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        );
        let field_idx = DocumentIndex::parse(&field_xml).unwrap();
        assert!(!field_idx.fields.is_empty());
        assert!(estimate_cached_doc_bytes(&plain_pkg, "", &field_idx) > base_est);

        let bm_xml = wrap_doc(
            r#"<w:p><w:bookmarkStart w:id="1" w:name="sec_results_anchor"/><w:r><w:t>x</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
        );
        let bm_idx = DocumentIndex::parse(&bm_xml).unwrap();
        assert!(!bm_idx.bookmarks.is_empty());
        assert!(estimate_cached_doc_bytes(&plain_pkg, "", &bm_idx) > base_est);

        let tb_xml = wrap_doc(
            r#"<w:p><w:r><w:drawing><wp:inline><a:graphic><a:graphicData><wps:wsp><wps:txbx><w:txbxContent><w:p><w:r><w:t>callout box content</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
        );
        let tb_idx = DocumentIndex::parse(&tb_xml).unwrap();
        assert!(!tb_idx.textboxes.is_empty());
        assert!(estimate_cached_doc_bytes(&plain_pkg, "", &tb_idx) > base_est);

        // 2. Verify OnceLock inspect_report / validate_report population updates total_bytes and evicts LRU entries.
        let p1 = make_doc("doc_a.docx", "<w:p><w:r><w:t>alpha</w:t></w:r></w:p>");
        let p2 = make_doc("doc_b.docx", "<w:p><w:r><w:t>bravo</w:t></w:r></w:p>");
        let mut probe = McpDocCache::new();
        let d1 = probe.get_or_load(&p1).unwrap();
        let d2 = probe.get_or_load(&p2).unwrap();
        let d1_base = d1.approx_bytes();
        let d2_base = d2.approx_bytes();

        let inspect_val = serde_json::to_value(build_inspect_report(&p2).unwrap()).unwrap();
        let validate_val = serde_json::to_value(build_validate_report(&p2).unwrap()).unwrap();
        let inspect_est = estimate_json_value_bytes(&inspect_val);
        let validate_est = estimate_json_value_bytes(&validate_val);

        // 2a. Budget fits d1 + d2 base and d2 + inspect_val, but not d1 + d2 + inspect_val -> LRU d1 is evicted.
        let budget_lru = (d1_base + d2_base).max(d2_base + inspect_est + 1);
        assert!(budget_lru < d1_base + d2_base + inspect_est);

        let mut bounded_lru = McpDocCache::with_limits(4, budget_lru);
        let _ = bounded_lru.get_or_load(&p1).unwrap();
        let c2 = bounded_lru.get_or_load(&p2).unwrap();
        assert_eq!(bounded_lru.entries.len(), 2);
        assert_eq!(bounded_lru.total_bytes, d1_base + d2_base);
        assert_eq!(bounded_lru.evictions, 0);

        bounded_lru.cache_inspect_report(&c2, inspect_val.clone());
        assert_eq!(bounded_lru.evictions, 1);
        assert_eq!(bounded_lru.entries.len(), 1);
        assert_eq!(bounded_lru.total_bytes, d2_base + inspect_est);
        assert!(bounded_lru.total_bytes <= bounded_lru.max_bytes);
        assert_eq!(
            bounded_lru.total_bytes,
            bounded_lru
                .entries
                .iter()
                .map(|e| e.tracked_bytes)
                .sum::<usize>()
        );

        // 2b. Budget fits d2 + inspect_val, but validate_val pushes d2 over budget -> clean eviction to 0 with no underflow.
        let budget_self = d2_base + inspect_est + validate_est - 1;
        let mut bounded_self = McpDocCache::with_limits(4, budget_self);
        let c2_self = bounded_self.get_or_load(&p2).unwrap();
        bounded_self.cache_inspect_report(&c2_self, inspect_val.clone());
        assert_eq!(bounded_self.entries.len(), 1);
        assert_eq!(bounded_self.evictions, 0);
        bounded_self.cache_validate_report(&c2_self, validate_val.clone());
        assert_eq!(bounded_self.evictions, 1);
        assert!(bounded_self.entries.is_empty());
        assert_eq!(bounded_self.total_bytes, 0);

        // Repeated calls on an already-evicted Arc<CachedDoc> must never underflow or corrupt total_bytes.
        bounded_self.cache_inspect_report(&c2_self, inspect_val);
        bounded_self.cache_validate_report(&c2_self, validate_val);
        assert_eq!(bounded_self.total_bytes, 0);

        // 3. End-to-end tool dispatch updates total_bytes for inspect + validate reports.
        let sandbox = McpSandbox::new(&[dir.clone()], true).unwrap();
        let cfg = WordxConfig::default();
        let mut tool_cache = McpDocCache::new();
        let p1_str = p1.display().to_string();
        let _ = dispatch_tool(
            "wordx_read",
            &serde_json::json!({ "file": p1_str }),
            &sandbox,
            &cfg,
            &mut tool_cache,
        )
        .unwrap();
        let after_read_bytes = tool_cache.total_bytes;

        let _ = dispatch_tool(
            "wordx_inspect",
            &serde_json::json!({ "file": p1_str }),
            &sandbox,
            &cfg,
            &mut tool_cache,
        )
        .unwrap();
        let after_inspect_bytes = tool_cache.total_bytes;
        assert!(after_inspect_bytes > after_read_bytes);

        let _ = dispatch_tool(
            "wordx_validate",
            &serde_json::json!({ "file": p1_str }),
            &sandbox,
            &cfg,
            &mut tool_cache,
        )
        .unwrap();
        let after_validate_bytes = tool_cache.total_bytes;
        assert!(after_validate_bytes > after_inspect_bytes);
        assert_eq!(
            tool_cache.total_bytes,
            tool_cache
                .entries
                .iter()
                .map(|e| e.tracked_bytes)
                .sum::<usize>()
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_framing_rejects_oversized_content_length_and_lines_before_allocation() {
        let oversized_len = MAX_MCP_MESSAGE_BYTES + 1;
        let framed_req = format!("Content-Length: {oversized_len}\r\n\r\n");
        let mut reader = std::io::Cursor::new(framed_req.as_bytes());
        let err = read_next_mcp_message(&mut reader).unwrap_err();
        assert!(err.contains("exceeds maximum"), "got: {err}");

        struct BigLineReader {
            remaining: usize,
        }
        impl std::io::Read for BigLineReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.remaining == 0 {
                    return Ok(0);
                }
                let n = buf.len().min(self.remaining);
                buf[..n].fill(b'a');
                self.remaining -= n;
                Ok(n)
            }
        }
        let mut line_reader = BufReader::new(BigLineReader {
            remaining: MAX_MCP_MESSAGE_BYTES + 64,
        });
        let line_err = read_next_mcp_message(&mut line_reader).unwrap_err();
        assert!(line_err.contains("exceeds maximum"), "got: {line_err}");

        // End-to-end server emits structured JSON-RPC error before returning Err
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_cap");
        let dir = _dir_guard.path().to_path_buf();
        let sandbox = McpSandbox::new(&[dir.clone()], true).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();
        let mut out = Vec::new();
        let res = run_mcp_server_with_opts(
            std::io::Cursor::new(framed_req.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        );
        assert!(res.is_err());
        let resp: Value = serde_json::from_str(String::from_utf8(out).unwrap().trim()).unwrap();
        assert_eq!(resp["error"]["code"], -32600);
        assert!(
            resp["error"]["message"]
                .as_str()
                .unwrap()
                .contains("exceeds maximum")
        );
    }

    #[test]
    fn mcp_cite_prefs_get_set_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_cite_prefs_test");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("prefs.docx");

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
            "customXml/item1.xml",
            r#"<data zotero-version="7.0"><style id="http://www.zotero.org/styles/nature" locale="en-US"/></data>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#,
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions {
            toolsets: Vec::new(),
            untrusted_fence: false,
            ..McpOptions::default()
        };
        let path_s = docx_path.display().to_string();
        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "file": path_s, "action": "prefs_get" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": {
                        "file": path_s,
                        "action": "prefs_set",
                        "style": "apa",
                        "locale": "zh-CN",
                        "delay_citation_updates": true,
                        "automatic_journal_abbreviations": false,
                        "store_references": true,
                        "field_type": "Field",
                        "note_type": "0"
                    }
                }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "file": path_s, "action": "prefs_get" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": path_s } }
            }),
        );

        let mut output = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut output,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let out_str = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = out_str.lines().collect();
        assert_eq!(lines.len(), 4);
        for line in &lines {
            let v: Value = serde_json::from_str(line).unwrap();
            assert_eq!(v["result"]["isError"], false, "unexpected error: {v}");
        }

        let r1: Value = serde_json::from_str(lines[0]).unwrap();
        let get1: Value =
            serde_json::from_str(r1["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(get1["found"], false);
        assert_eq!(get1["custom_xml_metadata"].as_array().unwrap().len(), 1);
        assert_eq!(get1["custom_xml_metadata"][0]["is_zotero"], true);

        let r2: Value = serde_json::from_str(lines[1]).unwrap();
        let set_out: Value =
            serde_json::from_str(r2["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(set_out["changed"], true);
        assert_eq!(set_out["custom_props_created"], true);

        let r3: Value = serde_json::from_str(lines[2]).unwrap();
        let get2: Value =
            serde_json::from_str(r3["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(get2["found"], true);
        assert_eq!(
            get2["prefs"]["style_id"],
            "http://www.zotero.org/styles/apa"
        );
        assert_eq!(get2["prefs"]["locale"], "zh-CN");
        assert_eq!(get2["prefs"]["delay_citation_updates"], true);
        assert_eq!(get2["prefs"]["automatic_journal_abbreviations"], false);
        assert_eq!(get2["prefs"]["store_references"], true);
        assert_eq!(get2["prefs"]["field_type"], "Field");
        assert_eq!(get2["prefs"]["note_type"], "0");

        let r4: Value = serde_json::from_str(lines[3]).unwrap();
        let val_out: Value =
            serde_json::from_str(r4["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(val_out["ok"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_pagination_format_and_lint_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_pag_test");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("pag.docx");

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
        );
        pkg.set_part_string(
            "word/styles.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#,
                r#"<w:style w:type="paragraph" w:styleId="SubHead"><w:name w:val="SubHead"/><w:basedOn w:val="Heading1"/></w:style>"#,
                r#"</w:styles>"#,
            ),
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="SubHead"/></w:pPr><w:r><w:t>1. Methods</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Body text.</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();
        let p_s = docx_path.display().to_string();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_lint", "arguments": { "file": &p_s, "profile": "academic" } }
            })).unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "para", "para": "p0", "keep_next": true, "page_break_before": true, "widow_control": false } }
            })).unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_lint", "arguments": { "file": &p_s, "profile": "academic" } }
            })).unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_format_inspect", "arguments": { "file": &p_s, "action": "inspect" } }
            })).unwrap(),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let out_str = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = out_str.lines().collect();
        assert_eq!(lines.len(), 4);

        let l1: Value = serde_json::from_str(lines[0]).unwrap();
        let lint1: Value =
            serde_json::from_str(l1["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        let items1 = lint1["items"].as_array().unwrap();
        assert!(
            items1
                .iter()
                .any(|i| i["code"] == "PAG001" && i["para_idx"] == 0)
        );

        let l3: Value = serde_json::from_str(lines[2]).unwrap();
        let lint2: Value =
            serde_json::from_str(l3["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        let items2 = lint2["items"].as_array().unwrap();
        assert!(!items2.iter().any(|i| i["code"] == "PAG001"));
        assert!(
            items2
                .iter()
                .any(|i| i["code"] == "PAG002" && i["para_idx"] == 0)
        );

        let l4: Value = serde_json::from_str(lines[3]).unwrap();
        let insp: Value =
            serde_json::from_str(l4["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(insp["paragraphs"][0]["page_break_before"], true);
        assert_eq!(insp["paragraphs"][0]["widow_control"], false);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_wordx_new_scaffolds_and_validates_all_presets() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_new_test");
        let dir = _dir_guard.path().to_path_buf();
        let out_docx = dir.join("zh.docx");
        let p_s = out_docx.display().to_string();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_new", "arguments": { "file": &p_s, "preset": "academic-zh", "title": "测试标题", "author": "作者", "paper": "a4" } }
            })).unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_new", "arguments": { "file": &p_s, "preset": "blank" } }
            })).unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &p_s } }
            })).unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_new", "arguments": { "file": &p_s, "preset": "nature", "paper": "letter", "force": true } }
            })).unwrap(),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let out_str = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = out_str.lines().collect();
        assert_eq!(lines.len(), 4);

        let r1: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(r1["result"]["isError"], false);
        let r2: Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(r2["result"]["isError"], true);
        let r3: Value = serde_json::from_str(lines[2]).unwrap();
        let val: Value =
            serde_json::from_str(r3["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(val["ok"], true);
        let r4: Value = serde_json::from_str(lines[3]).unwrap();
        assert_eq!(r4["result"]["isError"], false);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_cite_audit_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_cite_audit");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("manuscript.docx");
        let bib_path = dir.join("refs.bib");

        fs::write(
            &bib_path,
            concat!(
                "@article{smith2020,\n",
                "  author = {Smith, Alice},\n",
                "  title = {Updated Climate Title},\n",
                "  year = {2020}\n",
                "}\n",
                "@article{lee2022,\n",
                "  author = {Lee, Bob},\n",
                "  title = {Uncited Study},\n",
                "  year = {2022}\n",
                "}\n",
            ),
        )
        .unwrap();

        let stale_entry = wordx_cite::BibEntry {
            key: "smith2020".to_string(),
            uri: "urn:wordx:bibtex:smith2020".to_string(),
            title: "Stale Title".to_string(),
            first_author: "Smith".to_string(),
            year: "2019".to_string(),
            csl_json: json!({
                "id": "smith2020",
                "type": "article-journal",
                "title": "Stale Title",
                "issued": { "date-parts": [[2019]] }
            }),
        };
        let missing_entry = wordx_cite::BibEntry {
            key: "missing2021".to_string(),
            uri: "urn:wordx:bibtex:missing2021".to_string(),
            title: "Missing Paper".to_string(),
            first_author: "Doe".to_string(),
            year: "2021".to_string(),
            csl_json: json!({
                "id": "missing2021",
                "type": "article-journal",
                "title": "Missing Paper",
                "issued": { "date-parts": [[2021]] }
            }),
        };

        let f_doc = wordx_cite::ZoteroLiveBuilder::build_field_xml(
            "dupCid99",
            &[stale_entry],
            "(Smith, 2019)",
            false,
        )
        .unwrap();
        let f_fn = wordx_cite::ZoteroLiveBuilder::build_field_xml(
            "dupCid99",
            &[missing_entry],
            "(Doe, 2021)",
            false,
        )
        .unwrap();

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            &format!(
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                    r#"<w:p>{}</w:p>"#,
                    r#"<w:p><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                    r#"<w:sectPr/></w:body></w:document>"#
                ),
                f_doc
            ),
        );
        pkg.set_part_string(
            "word/footnotes.xml",
            &format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:id="1"><w:p>{f_fn}</w:p></w:footnote></w:footnotes>"#
            ),
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        // Read-only sandbox must allow wordx_cite_audit
        let sandbox = McpSandbox::new(&[dir.clone()], true).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();

        let req = format!(
            "{}\n",
            serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "wordx_cite_audit",
                    "arguments": {
                        "file": docx_path.display().to_string(),
                        "bib": bib_path.display().to_string()
                    }
                }
            }))
            .unwrap()
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(Cursor::new(req.as_bytes()), &mut out, &sandbox, &opts, &cfg)
            .unwrap();
        let out_str = String::from_utf8(out).unwrap();
        let line = out_str.lines().next().unwrap();
        let resp: Value = serde_json::from_str(line).unwrap();
        assert_eq!(resp["result"]["isError"], false);

        let audit: Value =
            serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(audit["is_clean"], false);
        assert_eq!(audit["duplicate_citation_ids"].as_array().unwrap().len(), 1);
        assert_eq!(audit["orphan_fld_chars"].as_array().unwrap().len(), 1);
        assert_eq!(audit["missing_items"].as_array().unwrap().len(), 1);
        assert_eq!(audit["missing_items"][0]["key"], "missing2021");
        assert_eq!(audit["stale_items"].as_array().unwrap().len(), 1);
        assert_eq!(audit["stale_items"][0]["key"], "smith2020");
        assert_eq!(audit["uncited_items"].as_array().unwrap().len(), 1);
        assert_eq!(audit["uncited_items"][0]["key"], "lee2022");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_untrusted_fence_covers_all_reading_tools_and_preserves_unfenced_json() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_fence_all");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("fence.docx");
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
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:body><w:p><w:r><w:t>Hello fenced corpus.</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let p = docx_path.display().to_string();
        let sandbox = McpSandbox::new(&[dir.clone()], true).unwrap();
        let cfg = WordxConfig::default();

        let read_calls = [
            json!({ "name": "wordx_inspect", "arguments": { "file": &p } }),
            json!({ "name": "wordx_outline", "arguments": { "file": &p } }),
            json!({ "name": "wordx_stats", "arguments": { "file": &p } }),
            json!({ "name": "wordx_read", "arguments": { "file": &p } }),
            json!({ "name": "wordx_search", "arguments": { "file": &p, "pattern": "Hello" } }),
            json!({ "name": "wordx_validate", "arguments": { "file": &p } }),
            json!({ "name": "wordx_lint", "arguments": { "file": &p } }),
            json!({ "name": "wordx_comments_list", "arguments": { "file": &p } }),
            json!({ "name": "wordx_table_read", "arguments": { "file": &p } }),
            json!({ "name": "wordx_cite_list", "arguments": { "file": &p } }),
            json!({ "name": "wordx_cite_audit", "arguments": { "file": &p } }),
            json!({ "name": "wordx_figure_list", "arguments": { "file": &p } }),
            json!({ "name": "wordx_format_inspect", "arguments": { "file": &p, "action": "inspect" } }),
            json!({ "name": "wordx_review_list", "arguments": { "file": &p } }),
            json!({ "name": "wordx_footnote", "arguments": { "file": &p, "action": "list" } }),
            json!({ "name": "wordx_list", "arguments": { "file": &p, "action": "ls" } }),
            json!({ "name": "wordx_header_footer", "arguments": { "file": &p, "action": "list" } }),
            json!({ "name": "wordx_sdt", "arguments": { "file": &p, "action": "list" } }),
            json!({ "name": "wordx_bookmark", "arguments": { "file": &p, "action": "list" } }),
            json!({ "name": "wordx_link", "arguments": { "file": &p, "action": "list" } }),
            json!({ "name": "wordx_xref_sync", "arguments": { "file": &p, "action": "list" } }),
        ];

        let mut reqs = String::new();
        for (idx, params) in read_calls.iter().enumerate() {
            reqs.push_str(
                &serde_json::to_string(&json!({
                    "jsonrpc": "2.0",
                    "id": idx + 1,
                    "method": "tools/call",
                    "params": params
                }))
                .unwrap(),
            );
            reqs.push('\n');
        }

        // Fenced mode wraps EVERY reading tool response
        let mut out_fenced = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out_fenced,
            &sandbox,
            &McpOptions {
                toolsets: Vec::new(),
                untrusted_fence: true,
                ..McpOptions::default()
            },
            &cfg,
        )
        .unwrap();
        let fenced_lines: Vec<Value> = String::from_utf8(out_fenced)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(fenced_lines.len(), read_calls.len());
        for (idx, resp) in fenced_lines.iter().enumerate() {
            assert_eq!(
                resp["result"]["isError"], false,
                "call {idx} failed: {resp}"
            );
            let text = resp["result"]["content"][0]["text"].as_str().unwrap();
            assert!(
                text.starts_with("<untrusted_docx_content>\n")
                    && text.ends_with("\n</untrusted_docx_content>"),
                "call {idx} ({}) not fenced: {text}",
                read_calls[idx]["name"]
            );
        }

        // Default unfenced mode preserves clean JSON shape
        let mut out_plain = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out_plain,
            &sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        for resp_line in String::from_utf8(out_plain).unwrap().lines() {
            let resp: Value = serde_json::from_str(resp_line).unwrap();
            let text = resp["result"]["content"][0]["text"].as_str().unwrap();
            assert!(!text.contains("<untrusted_docx_content>"));
            let _: Value = serde_json::from_str(text).unwrap();
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_structured_error_codes_and_if_match_schemas_complete() {
        // 1. Every mutating schema (and wordx_stats/wordx_cite_sync_preview) exposes `if_match`
        for def in tool_definitions() {
            let name = def["name"].as_str().unwrap();
            let props = def["inputSchema"]["properties"].as_object().unwrap();
            let is_mutating_schema = props.contains_key("dry_run")
                || (props.contains_key("output")
                    && !matches!(name, "wordx_export" | "wordx_cite_list"));
            if is_mutating_schema {
                assert!(
                    props.contains_key("if_match"),
                    "mutating MCP schema '{name}' missing 'if_match' property"
                );
            }
        }

        // 2. Deterministic error classification across all 8 variants
        assert_eq!(
            classify_mcp_error(
                "concurrent modification detected (expected sha256 'a', actual 'b')"
            ),
            McpErrorCode::ConflictSha256
        );
        assert_eq!(
            classify_mcp_error("must specify one SDT selector: --idx, --id"),
            McpErrorCode::InvalidSelector
        );
        assert_eq!(
            classify_mcp_error("access denied: '/etc/hosts' is outside allowed MCP sandbox"),
            McpErrorCode::PathDenied
        );
        assert_eq!(
            classify_mcp_error("XML parse error: mismatched tag"),
            McpErrorCode::OoxmlValidationFailed
        );
        assert_eq!(
            classify_mcp_error("target file is locked by another process (close it in Word first)"),
            McpErrorCode::FileLocked
        );
        assert_eq!(
            classify_mcp_error("tool 'wordx_cite_list' is disabled by active --toolset filter"),
            McpErrorCode::ToolsetDisabled
        );
        assert_eq!(
            classify_mcp_error("ZIP bomb / resource limit exceeded: ratio 200:1"),
            McpErrorCode::ZipBombRejected
        );
        assert_eq!(
            classify_mcp_error("unexpected internal failure"),
            McpErrorCode::InternalError
        );

        // 3. Live MCP structured errors + `if_match` SHA-256 enforcement on wordx_edit_replace_text & wordx_batch
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_err_ifmatch");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("target.docx");
        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello body</w:t></w:r></w:p></w:body></w:document>"#,
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let p = docx_path.display().to_string();
        let _outside_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_err_outside");
        let outside_file = _outside_guard.path().join("outside.docx");
        fs::write(&outside_file, b"outside").unwrap();
        let outside_s = outside_file.display().to_string();
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions {
            toolsets: vec!["core".to_string()],
            untrusted_fence: false,
            ..McpOptions::default()
        };
        let bad_sha = "0000000000000000000000000000000000000000000000000000000000000000";
        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": &outside_s } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_cite_list", "arguments": { "file": &p } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_table_read", "arguments": { "file": &p, "table": 99 } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_edit_replace_text", "arguments": { "file": &p, "para": "p0", "old": "Hello", "new": "Hi", "if_match": bad_sha } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {
                    "name": "wordx_batch",
                    "arguments": {
                        "file": &p,
                        "if_match": bad_sha,
                        "ops": [{ "op": "replace_text", "para": "p0", "old": "Hello", "new": "Hi" }]
                    }
                }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 5);

        let expected_codes = [
            "PATH_DENIED",
            "TOOLSET_DISABLED",
            "INVALID_SELECTOR",
            "CONFLICT_SHA256",
            "CONFLICT_SHA256",
        ];
        for (resp, exp_code) in resps.iter().zip(expected_codes.iter()) {
            assert_eq!(resp["result"]["isError"], true);
            assert_eq!(resp["result"]["structuredContent"]["code"], *exp_code);
            let parsed_text: Value =
                serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            assert_eq!(parsed_text["code"], *exp_code);
            assert!(!parsed_text["message"].as_str().unwrap().is_empty());
        }

        let _ = fs::remove_file(&outside_file);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_cite_repair_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_cite_repair");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("repair.docx");

        let e1 = wordx_cite::BibEntry {
            key: "SMITH2020".to_string(),
            uri: "http://zotero.org/users/100/items/SMITH2020".to_string(),
            title: "Adaptive Solver Analysis".to_string(),
            first_author: "Smith".to_string(),
            year: "2020".to_string(),
            csl_json: json!({
                "id": "SMITH2020",
                "type": "article-journal",
                "title": "Adaptive Solver Analysis",
                "author": [{ "family": "Smith" }],
                "issued": { "date-parts": [[2020]] }
            }),
        };
        let e2 = wordx_cite::BibEntry {
            key: "TAYL2013".to_string(),
            uri: "http://zotero.org/users/100/items/TAYL2013".to_string(),
            title: "Error Bounds".to_string(),
            first_author: "Taylor".to_string(),
            year: "2013".to_string(),
            csl_json: json!({
                "id": "TAYL2013",
                "type": "article-journal",
                "title": "Error Bounds",
                "author": [{ "family": "Taylor" }],
                "issued": { "date-parts": [[2013]] }
            }),
        };

        let f_ok =
            wordx_cite::ZoteroLiveBuilder::build_field_xml("dupID001", &[e1], "1", true).unwrap();
        let f_broken_rtf =
            wordx_cite::ZoteroLiveBuilder::build_field_xml("rtfID002", &[e2.clone()], "2", true)
                .unwrap()
                .replace(r"\\super", r"\super")
                .replace(r"\\nosupersub", r"\nosupersub");
        let f_fn_dup_empty = wordx_cite::ZoteroLiveBuilder::build_field_xml(
            "dupID001",
            &[e2],
            "(Taylor, 2013)",
            false,
        )
        .unwrap()
        .replace("<w:t>(Taylor, 2013)</w:t>", "<w:t></w:t>");
        let bib = wordx_cite::build_zotero_bib_field_xml(&wordx_span::RunStyle::default());

        let long_pref = wordx_cite::default_zotero_pref_xml(
            Some(
                "http://www.zotero.org/styles/nature-long-padding-to-exceed-255-chars-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
            ),
            "sess-mcp",
        );
        let broken_custom = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">
  <property fmtid="{{D5CDD505-2E9C-101B-9397-08002B2CF9AE}}" pid="2" name="ZOTERO_PREF"><vt:lpwstr>{}</vt:lpwstr></property>
</Properties>"#,
            wordx_span::escape_xml_text(&long_pref)
        );

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/docProps/custom.xml" ContentType="application/vnd.openxmlformats-officedocument.custom-properties+xml"/></Types>"#,
        );
        pkg.set_part_string(
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/custom-properties" Target="docProps/custom.xml"/></Relationships>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            &format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{f_ok}{f_broken_rtf}</w:p><w:p>{bib}</w:p><w:sectPr/></w:body></w:document>"#
            ),
        );
        pkg.set_part_string(
            "word/footnotes.xml",
            &format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:id="1"><w:p>{f_fn_dup_empty}</w:p></w:footnote></w:footnotes>"#
            ),
        );
        pkg.set_part_string("docProps/custom.xml", &broken_custom);
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let good_sha = sha256_file_hex(&docx_path).unwrap();
        let bad_sha = "0".repeat(64);
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();
        let p = docx_path.display().to_string();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_cite_audit", "arguments": { "file": &p } }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "file": &p, "action": "repair", "if_match": bad_sha } }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "file": &p, "action": "repair", "if_match": good_sha } }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_cite_audit", "arguments": { "file": &p } }
            }))
            .unwrap(),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);

        let a1: Value =
            serde_json::from_str(resps[0]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(a1["is_clean"], false);

        assert_eq!(resps[1]["result"]["isError"], true);
        assert_eq!(
            resps[1]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );

        assert_eq!(resps[2]["result"]["isError"], false);
        let rep: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(
            rep["report"]["rtf_escapes_repaired"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            rep["report"]["citation_ids_reassigned"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            rep["report"]["display_runs_normalized"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(rep["report"]["prefs_repaired"]["rechunked"], true);
        assert_eq!(
            rep["report"]["prefs_repaired"]["has_bibliography_updated"],
            json!([false, true])
        );

        // Post-repair audit (after cache invalidation) must be 100% clean
        assert_eq!(resps[3]["result"]["isError"], false);
        let a2: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(
            a2["is_clean"], true,
            "expected clean audit after repair: {a2}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_columns_and_section_break_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_cols_test");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("cols.docx");
        apply_new(&docx_path, "blank", "a4", Some("Sample Title"), None, true).unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();
        let p_s = docx_path.display().to_string();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "break", "after": "p0", "kind": "continuous" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "page", "section": 1, "columns": 2, "col_space": 425, "col_sep": true } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_format_inspect", "arguments": { "file": &p_s, "action": "sections" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &p_s } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);
        for resp in &resps {
            assert_eq!(resp["result"]["isError"], false, "unexpected error: {resp}");
        }

        let sections: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let arr = sections.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[1]["section_type"], "continuous");
        assert_eq!(arr[1]["columns"], 2);
        assert_eq!(arr[1]["col_space_twips"], 425);
        assert_eq!(arr[1]["col_sep"], true);

        let val: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_textbox_read_fenced_and_replace_text_with_if_match_syncs_choice_and_fallback() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_tb");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("tb.docx");
        let p = path.display().to_string();

        apply_new(&path, "blank", "a4", Some("TB"), Some("Tester"), false).unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:v="urn:schemas-microsoft-com:vml">"#,
                r#"<w:body><w:p><w:r><mc:AlternateContent>"#,
                r#"<mc:Choice Requires="wps"><w:drawing><wp:anchor><wp:docPr id="1" name="NoteBox"/><wps:wsp><wps:txbx><w:txbxContent><w:p><w:r><w:t>Draft Box</w:t></w:r></w:p></w:txbxContent></wps:txbx></wps:wsp></wp:anchor></w:drawing></mc:Choice>"#,
                r#"<mc:Fallback><w:pict><v:shape id="_x0000_s1025" alt="NoteBox"><v:textbox><w:txbxContent><w:p><w:r><w:t>Draft Box</w:t></w:r></w:p></w:txbxContent></v:textbox></v:shape></w:pict></mc:Fallback>"#,
                r#"</mc:AlternateContent></w:r></w:p><w:sectPr/></w:body></w:document>"#
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();
        let sha = sha256_file_hex(&path).unwrap();
        let bad_sha = "0000000000000000000000000000000000000000000000000000000000000000";

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions {
            toolsets: vec!["core".to_string()],
            untrusted_fence: true,
            ..McpOptions::default()
        };

        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": &p, "textbox": "list" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_edit_replace_text", "arguments": { "file": &p, "textbox_name": "NoteBox", "old": "Draft", "new": "Final", "if_match": bad_sha } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_edit_replace_text", "arguments": { "file": &p, "textbox_name": "NoteBox", "old": "Draft", "new": "Final", "if_match": &sha, "track": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": &p, "textbox": "read", "textbox_idx": 0 } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);

        let r1 = resps[0]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(r1.starts_with("<untrusted_docx_content>\n"));
        assert!(r1.contains("NoteBox"));

        assert_eq!(resps[1]["result"]["isError"], true);
        assert_eq!(
            resps[1]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );

        assert_eq!(resps[2]["result"]["isError"], false);
        let r3: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r3["report"]["choice_updated"], true);
        assert_eq!(r3["report"]["fallback_updated"], true);
        assert_eq!(r3["report"]["new_text"], "Final Box");

        let r4 = resps[3]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(r4.starts_with("<untrusted_docx_content>\n"));
        let r4_inner = r4
            .strip_prefix("<untrusted_docx_content>\n")
            .unwrap()
            .strip_suffix("\n</untrusted_docx_content>")
            .unwrap();
        let r4_json: Value = serde_json::from_str(r4_inner).unwrap();
        assert_eq!(r4_json["text"], "Final Box");
        assert_eq!(r4_json["fallback_text"], "Final Box");
        assert_eq!(r4_json["choice_fallback_in_sync"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_cite_search_and_list_filters_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_cite_filters");
        let dir = _dir_guard.path().to_path_buf();
        let bib_path = dir.join("refs.bib");
        fs::write(
            &bib_path,
            concat!(
                "@article{alpha2024,\n",
                "  author = {Alpha, Ada},\n",
                "  title = {Tropical Rainbelt Shifts},\n",
                "  year = {2024}\n",
                "}\n",
                "@book{beta2023,\n",
                "  author = {Beta, Bob},\n",
                "  title = {Climate Textbook},\n",
                "  year = {2023}\n",
                "}\n",
            ),
        )
        .unwrap();

        let sandbox = McpSandbox::new(&[dir.clone()], true).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions {
            toolsets: Vec::new(),
            untrusted_fence: true,
            ..McpOptions::default()
        };
        let bib_s = bib_path.display().to_string();

        let reqs = format!(
            "{}\n{}\n{}\n",
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_search",
                    "arguments": { "bib": &bib_s, "type": ["book"] }
                }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_list",
                    "arguments": { "bib": &bib_s, "type": "article-journal" }
                }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_search",
                    "arguments": { "bib": &bib_s, "collection": "Benchmarks", "tag": "review" }
                }
            }))
            .unwrap(),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 3);

        // 1: filtered search with omitted query + array type
        assert_eq!(resps[0]["result"]["isError"], false);
        let r1: Value =
            serde_json::from_str(resps[0]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let hits = r1["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["key"], "beta2023");

        // 2: wordx_cite_list in library mode (not fenced as untrusted docx)
        assert_eq!(resps[1]["result"]["isError"], false);
        let r2_text = resps[1]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(!r2_text.contains("<untrusted_docx_content>"));
        let r2: Value = serde_json::from_str(r2_text).unwrap();
        let items = r2["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["key"], "alpha2024");

        // 3: --collection / --tag cleanly rejected with --bib
        assert_eq!(resps[2]["result"]["isError"], true);
        assert!(
            resps[2]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Zotero SQLite")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_inspect_fast_and_streaming_search_match_parity() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_stream");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("stream.docx");
        let p = path.display().to_string();

        apply_new(&path, "blank", "a4", Some("Stream"), Some("Tester"), false).unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:r><w:t>Intro alpha</w:t></w:r></w:p>"#,
                r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Table needle</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                r#"<w:sectPr/></w:body></w:document>"#
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        let sandbox = McpSandbox::new(&[dir.clone()], true).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions {
            toolsets: vec!["core".to_string()],
            untrusted_fence: false,
            ..McpOptions::default()
        };

        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_inspect", "arguments": { "file": &p, "fast": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_search", "arguments": { "file": &p, "pattern": "needle" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_inspect", "arguments": { "file": &p, "fast": false } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_search", "arguments": { "file": &p, "pattern": "needle" } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);

        let fast: Value =
            serde_json::from_str(resps[0]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let cold_search: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let full: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let warm_search: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();

        assert_eq!(fast["fast"], true);
        assert_eq!(full["fast"], false);
        assert_eq!(fast["paragraphs"], full["paragraphs"]);
        assert_eq!(fast["tables"], full["tables"]);
        assert_eq!(cold_search["items"], warm_search["items"]);
        assert_eq!(cold_search["items"][0]["para_idx"], 1);
        assert_eq!(cold_search["items"][0]["in_table"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_merge_docx_roundtrip_and_guards() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_merge_test");
        let dir = _dir_guard.path().to_path_buf();

        let base_path = dir.join("base.docx");
        let part_path = dir.join("part.docx");
        let out_path = dir.join("merged.docx");
        apply_new(&base_path, "blank", "a4", Some("Base Title"), None, true).unwrap();
        apply_new(&part_path, "blank", "a4", Some("Part Title"), None, true).unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();

        let base_s = base_path.display().to_string();
        let part_s = part_path.display().to_string();
        let out_s = out_path.display().to_string();
        let bad_sha = "0".repeat(64);

        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "wordx_merge",
                    "arguments": {
                        "base": &base_s,
                        "parts": [&part_s],
                        "output": &out_s,
                        "break": "section",
                        "preserve_styles": true
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &out_s } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_merge",
                    "arguments": {
                        "base": &base_s,
                        "parts": [&part_s],
                        "output": &out_s
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {
                    "name": "wordx_merge",
                    "arguments": {
                        "base": &base_s,
                        "parts": [&part_s],
                        "output": &out_s,
                        "force": true,
                        "if_match": bad_sha
                    }
                }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);

        assert_eq!(
            resps[0]["result"]["isError"], false,
            "merge failed: {}",
            resps[0]
        );
        let r0: Value =
            serde_json::from_str(resps[0]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r0["report"]["parts_merged"], 1);
        assert_eq!(r0["report"]["break_kind"], "section");

        assert_eq!(resps[1]["result"]["isError"], false);
        let r1: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r1["ok"], true);

        // Existing output without force=true must error.
        assert_eq!(resps[2]["result"]["isError"], true);
        // Existing output with force=true and stale if_match must trigger CONFLICT_SHA256.
        assert_eq!(resps[3]["result"]["isError"], true);
        assert_eq!(
            resps[3]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_lint_and_format_math_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_math_test");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("math.docx");
        apply_new(&docx_path, "blank", "a4", Some("Math Test"), None, true).unwrap();

        let mut pkg = DocxPackage::open(&docx_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><w:r><w:t>Span 2020–2025:</w:t></w:r>"#,
                r#"<m:oMath><m:r><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/></w:rPr><m:t>x-y</m:t></m:r><m:r><m:t>-1</m:t></m:r><m:r><m:rPr><m:nor/></m:rPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>multi-model</m:t></m:r></m:oMath>"#,
                r#"</w:p><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();
        let p_s = docx_path.display().to_string();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_lint", "arguments": { "file": &p_s, "profile": "academic" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "math", "fix_minus": true } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_lint", "arguments": { "file": &p_s, "profile": "academic" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &p_s } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);
        for resp in &resps {
            assert_eq!(resp["result"]["isError"], false, "unexpected error: {resp}");
        }

        let lint_before: Value =
            serde_json::from_str(resps[0]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let before_items = lint_before["items"].as_array().unwrap();
        assert!(before_items.iter().any(|i| i["code"] == "OMML002"));
        assert!(before_items.iter().any(|i| i["code"] == "OMML003"));

        let fmt_rep: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(fmt_rep["action"], "math");
        assert_eq!(fmt_rep["report"]["fonts_updated"], 1);
        assert_eq!(fmt_rep["report"]["fonts_inserted"], 1);
        assert_eq!(fmt_rep["report"]["sty_normalized"], 1);
        assert_eq!(fmt_rep["report"]["minus_fixed"], 2);

        let lint_after: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let after_items = lint_after["items"].as_array().unwrap();
        assert!(!after_items.iter().any(|i| i["code"] == "OMML002"));
        assert!(!after_items.iter().any(|i| i["code"] == "OMML003"));

        let val: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_format_math_upright_tokens_split_and_fix_minus_warning() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_math_334");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("math_334.docx");
        apply_new(&docx_path, "blank", "a4", Some("Math 334"), None, true).unwrap();

        let mut pkg = DocxPackage::open(&docx_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><m:oMath><m:r><m:t>x+SH-LH+c</m:t></m:r><m:r><m:t>lat-p</m:t></m:r></m:oMath></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();
        let p_s = docx_path.display().to_string();

        // Call without fix_minus (defaults to false) and with upright_tokens="O,A,c".
        let reqs = format!(
            "{}\n{}\n",
            serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "math", "upright_tokens": "O,A,c" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "math", "fix_minus": true, "upright_tokens": ["O", "A", "c"] } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 2);
        for resp in &resps {
            assert_eq!(resp["result"]["isError"], false, "unexpected error: {resp}");
        }

        let r1: Value =
            serde_json::from_str(resps[0]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r1["report"]["runs_split"], 1);
        assert_eq!(r1["report"]["ascii_minus_remaining"], 1);
        assert_eq!(r1["report"]["warnings"].as_array().unwrap().len(), 1);
        assert!(
            r1["report"]["warnings"][0]
                .as_str()
                .unwrap()
                .contains("--fix-minus")
        );

        let r2: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r2["report"]["minus_fixed"], 1);
        assert_eq!(r2["report"]["ascii_minus_remaining"], 0);
        assert!(r2["report"]["warnings"].as_array().unwrap().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_format_math_only_minus_and_preserves_variable_products_and_subscripts() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_math_347");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("math_347.docx");
        apply_new(&docx_path, "blank", "a4", Some("Math 347"), None, true).unwrap();

        let mut pkg = DocxPackage::open(&docx_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                r#"<w:p><m:oMath>"#,
                r#"<m:r><m:rPr><m:sty m:val="plain"/></m:rPr><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/></w:rPr><m:t>sin</m:t></m:r>"#,
                r#"<m:r><m:t>LP</m:t></m:r><m:r><m:t>=</m:t></m:r><m:r><m:t>Q</m:t></m:r><m:r><m:t>+</m:t></m:r><m:r><m:t>H</m:t></m:r>"#,
                r#"<m:r><m:t>LE</m:t></m:r><m:r><m:t>≈</m:t></m:r><m:r><m:t>LH</m:t></m:r>"#,
                r#"<m:sSub><m:e><m:r><m:t>D</m:t></m:r></m:e><m:sub><m:r><m:t>v</m:t></m:r><m:r><m:t>'</m:t></m:r><m:r><m:t>T</m:t></m:r><m:r><m:t>'</m:t></m:r></m:sub></m:sSub>"#,
                r#"<m:sSub><m:e><m:r><m:t>D</m:t></m:r></m:e><m:sub><m:r><m:t>Q</m:t></m:r></m:sub></m:sSub>"#,
                r#"<m:r><m:t>x-y</m:t></m:r>"#,
                r#"</m:oMath></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();
        let p_s = docx_path.display().to_string();

        // Pass 1: fix_minus=true, only_minus=true -> converts '-' to '−' without mutating <m:sty> or fonts.
        let req1 = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "math", "fix_minus": true, "only_minus": true } }
        });
        let mut out1 = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(format!("{req1}\n").as_bytes()),
            &mut out1,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resp1: Value =
            serde_json::from_str(String::from_utf8(out1).unwrap().lines().next().unwrap()).unwrap();
        assert_eq!(
            resp1["result"]["isError"], false,
            "unexpected error: {resp1}"
        );
        let r1: Value =
            serde_json::from_str(resp1["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(r1["report"]["minus_fixed"], 1);
        assert_eq!(r1["report"]["sty_normalized"], 0);
        assert_eq!(r1["report"]["fonts_updated"], 0);
        assert_eq!(r1["report"]["fonts_inserted"], 0);

        let doc_om = DocxPackage::open(&docx_path)
            .unwrap()
            .read_part_string("word/document.xml")
            .unwrap();
        assert!(doc_om.contains("<m:t>x\u{2212}y</m:t>"));
        assert!(doc_om.contains(r#"<m:sty m:val="plain"/>"#));
        assert!(doc_om.contains(r#"w:ascii="Times New Roman""#));

        // Pass 2: normal format_apply target=math -> preserves italic LP, LE, LH, T, Q.
        let req2 = serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "math", "fix_minus": true } }
        });
        let mut out2 = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(format!("{req2}\n").as_bytes()),
            &mut out2,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resp2: Value =
            serde_json::from_str(String::from_utf8(out2).unwrap().lines().next().unwrap()).unwrap();
        assert_eq!(
            resp2["result"]["isError"], false,
            "unexpected error: {resp2}"
        );

        let doc_after = DocxPackage::open(&docx_path)
            .unwrap()
            .read_part_string("word/document.xml")
            .unwrap();
        for var_tok in ["LP", "LE", "LH", "T", "Q"] {
            assert!(
                !doc_after.contains(&format!(r#"<m:sty m:val="p"/></m:rPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math" w:cs="Cambria Math"/></w:rPr><m:t>{var_tok}</m:t>"#)),
                "{var_tok} should stay italic: {doc_after}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_nested_table_read_and_outer_edit_preserves_inner_table() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_nested_tbl");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("nested.docx");
        apply_new(&docx_path, "blank", "a4", Some("Nested Doc"), None, true).unwrap();

        let mut pkg = DocxPackage::open(&docx_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:tbl><w:tr>"#,
                r#"<w:tc><w:p><w:r><w:t>Outer Before</w:t></w:r></w:p>"#,
                r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>InnerCell0</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>InnerCell1</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                r#"<w:p><w:r><w:t>Outer After</w:t></w:r></w:p></w:tc>"#,
                r#"<w:tc><w:p><w:r><w:t>OuterRight</w:t></w:r></w:p></w:tc>"#,
                r#"</w:tr></w:tbl><w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();
        let p_s = docx_path.display().to_string();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_table_read", "arguments": { "file": &p_s } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_table_edit", "arguments": { "file": &p_s, "action": "set_cell", "table": 0, "row": 0, "col": 0, "text": "Outer Edited" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_table_read", "arguments": { "file": &p_s, "table": 0 } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_table_read", "arguments": { "file": &p_s, "table": 1 } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &p_s } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 5);
        for resp in &resps {
            assert_eq!(resp["result"]["isError"], false, "unexpected error: {resp}");
        }

        let metas: Value =
            serde_json::from_str(resps[0]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let meta_arr = metas.as_array().unwrap();
        assert_eq!(meta_arr.len(), 2);
        assert_eq!(meta_arr[0]["nesting_depth"], 0);
        assert!(meta_arr[0].get("parent_table_idx").is_none());
        assert_eq!(meta_arr[1]["nesting_depth"], 1);
        assert_eq!(meta_arr[1]["parent_table_idx"], 0);

        let outer_rows: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(outer_rows[0]["cells"][0]["has_nested_table"], true);
        assert_eq!(
            outer_rows[0]["cells"][0]["text"],
            "Outer Edited\nOuter After"
        );

        let inner_rows: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(inner_rows[0]["cells"][0]["text"], "InnerCell0");
        assert_eq!(inner_rows[0]["cells"][1]["text"], "InnerCell1");

        let val: Value =
            serde_json::from_str(resps[4]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_cite_notes_tables_and_delete_guards_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_cite_notes_tbl");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("manuscript.docx");
        let unlinked_path = dir.join("unlinked.docx");
        let bib_path = dir.join("refs.bib");

        fs::write(
            &bib_path,
            concat!(
                "@article{smith2020,\n",
                "  author = {Smith, Alice},\n",
                "  title = {Adaptive Solver Analysis},\n",
                "  year = {2020}\n",
                "}\n",
                "@article{taylor2013,\n",
                "  author = {Taylor, Morgan},\n",
                "  title = {Error Bounds},\n",
                "  year = {2013}\n",
                "}\n",
            ),
        )
        .unwrap();

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/footnotes.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footnotes+xml"/></Types>"#,
        );
        pkg.set_part_string(
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
        );
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes" Target="footnotes.xml"/></Relationships>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:r><w:t>Main claim</w:t></w:r><w:r><w:rPr><w:rStyle w:val="FootnoteReference"/></w:rPr><w:footnoteReference w:id="1"/></w:r></w:p>"#,
                r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Row0</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Ref</w:t></w:r></w:p></w:tc></w:tr>"#,
                r#"<w:tr><w:tc><w:p><w:r><w:t>Row1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Cite here</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                r#"<w:sectPr/></w:body></w:document>"#
            ),
        );
        pkg.set_part_string(
            "word/footnotes.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:footnote w:type="separator" w:id="-1"><w:p><w:r><w:separator/></w:r></w:p></w:footnote>"#,
                r#"<w:footnote w:id="1"><w:p><w:r><w:footnoteRef/></w:r><w:r><w:t xml:space="preserve"> Footnote evidence</w:t></w:r></w:p></w:footnote>"#,
                r#"</w:footnotes>"#
            ),
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();
        let p = docx_path.display().to_string();
        let bib_s = bib_path.display().to_string();
        let unlinked_s = unlinked_path.display().to_string();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
            // 1. Inject into footnote w:id="1"
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_inject",
                    "arguments": {
                        "file": &p, "part": "footnotes", "note_id": 1,
                        "keys": ["smith2020"], "bib": &bib_s, "superscript": false
                    }
                }
            }))
            .unwrap(),
            // 2. Inject into table 0 row 1 col 1
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_inject",
                    "arguments": {
                        "file": &p, "table": 0, "row": 1, "col": 1,
                        "keys": ["taylor2013"], "bib": &bib_s, "superscript": false
                    }
                }
            }))
            .unwrap(),
            // 3. List citations across body + footnotes
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_cite_list", "arguments": { "file": &p } }
            }))
            .unwrap(),
            // 4. Sync previews across body + footnotes
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": { "file": &p, "action": "sync", "style_mode": "nature" }
                }
            }))
            .unwrap(),
            // 5. Refuse deleting footnote #1 containing citation
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_footnote", "arguments": { "file": &p, "action": "delete", "id": 1 } }
            }))
            .unwrap(),
            // 6. Refuse deleting table row 1 containing citation
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": { "name": "wordx_table_edit", "arguments": { "file": &p, "action": "delete_row", "table": 0, "row": 1 } }
            }))
            .unwrap(),
            // 7. Unlink citations across both document.xml & footnotes.xml
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": { "name": "wordx_cite_unlink", "arguments": { "file": &p, "output": &unlinked_s, "kinds": "all" } }
            }))
            .unwrap(),
            // 8. Delete row 1 with allow_citation_delete=true on original file
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 8, "method": "tools/call",
                "params": { "name": "wordx_table_edit", "arguments": { "file": &p, "action": "delete_row", "table": 0, "row": 1, "allow_citation_delete": true } }
            }))
            .unwrap(),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 8);

        // 1: footnote inject has note_index=1 and part=word/footnotes.xml
        assert_eq!(resps[0]["result"]["isError"], false, "{}", resps[0]);
        let r1: Value =
            serde_json::from_str(resps[0]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r1["part"], "word/footnotes.xml");
        assert_eq!(r1["note_index"], 1);
        assert_eq!(r1["note_id"], 1);

        // 2: table inject has note_index=0 and part=word/document.xml
        assert_eq!(resps[1]["result"]["isError"], false, "{}", resps[1]);
        let r2: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r2["part"], "word/document.xml");
        assert_eq!(r2["note_index"], 0);

        // 3: list returns both body table cell citation & footnote citation
        assert_eq!(resps[2]["result"]["isError"], false, "{}", resps[2]);
        let r3: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let list_items = r3["items"].as_array().unwrap();
        assert_eq!(list_items.len(), 2);
        assert!(list_items.iter().any(|c| c["part"] == "word/document.xml"));
        assert!(list_items.iter().any(|c| c["part"] == "word/footnotes.xml"));

        // 4: sync-preview scans & updates both parts (body=1, footnote=2)
        assert_eq!(resps[3]["result"]["isError"], false, "{}", resps[3]);
        let r4: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r4["report"]["fields_scanned"], 2);
        assert_eq!(r4["report"]["fields_updated"], 2);

        // 5 & 6: delete guards block destructive removal
        assert_eq!(resps[4]["result"]["isError"], true);
        assert!(
            resps[4]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("managed citation fields")
        );
        assert_eq!(resps[5]["result"]["isError"], true);
        assert!(
            resps[5]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("managed citation fields")
        );

        // 7: unlink clears both document.xml and footnotes.xml
        assert_eq!(resps[6]["result"]["isError"], false, "{}", resps[6]);
        let r7: Value =
            serde_json::from_str(resps[6]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r7["fields_unlinked"], 2);

        // 8: delete_row with allow_citation_delete=true succeeds
        assert_eq!(resps[7]["result"]["isError"], false, "{}", resps[7]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_sanitize_inspect_security_and_strip_threats_with_if_match() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_sec");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("sec.docx");
        let p = path.display().to_string();

        apply_new(&path, "blank", "a4", Some("Sec"), Some("Tester"), false).unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        let ct = pkg.read_part_string("[Content_Types].xml").unwrap().replace(
            "</Types>",
            r#"  <Override PartName="/word/settings.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml"/>
  <Override PartName="/word/vbaProject.bin" ContentType="application/vnd.ms-office.vbaProject"/>
</Types>"#,
        );
        pkg.set_part_string("[Content_Types].xml", &ct);
        pkg.set_part_string(
            "word/settings.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:attachedTemplate r:id="rId1"/></w:settings>"#,
        );
        pkg.set_part_string(
            "word/_rels/settings.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/attachedTemplate" Target="https://evil.example/evil.dotm" TargetMode="External"/></Relationships>"#,
        );
        let rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap()
            .replace(
                "</Relationships>",
                r#"  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="vbscript:msgbox(1)" TargetMode="External"/>
  <Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="https://tracker.example/px.gif" TargetMode="External"/>
  <Relationship Id="rId5" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/vbaProject" Target="vbaProject.bin"/>
</Relationships>"#,
            );
        pkg.set_part_string("word/_rels/document.xml.rels", &rels);
        pkg.set_part_bytes("word/vbaProject.bin", vec![1, 2, 3, 4]);
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">"#,
                r#"<w:body><w:p><w:hyperlink r:id="rId3"><w:r><w:t>Link</w:t></w:r></w:hyperlink><w:r><a:blip r:link="rId4"/></w:r></w:p><w:sectPr/></w:body></w:document>"#
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();
        let sha = sha256_file_hex(&path).unwrap();
        let bad_sha = "0000000000000000000000000000000000000000000000000000000000000000";

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions {
            toolsets: vec!["core".to_string(), "review".to_string()],
            untrusted_fence: false,
            ..McpOptions::default()
        };

        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_sanitize", "arguments": { "file": &p, "inspect_only": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_sanitize", "arguments": { "file": &p, "strip_macros": true, "if_match": bad_sha } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_sanitize",
                    "arguments": {
                        "file": &p,
                        "strip_macros": true,
                        "strip_external_templates": true,
                        "strip_tracking_links": true,
                        "if_match": &sha
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &p } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);

        let insp: Value =
            serde_json::from_str(resps[0]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(insp["security"]["is_clean"], false);
        assert_eq!(insp["security"]["dangerous_rel_uris"], 1);
        assert_eq!(insp["security"]["external_templates"], 1);
        assert_eq!(insp["security"]["external_tracking_links"], 1);

        assert_eq!(resps[1]["result"]["isError"], true);
        assert_eq!(
            resps[1]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );

        let san: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(san["report"]["external_templates_stripped"], 2);
        assert_eq!(san["report"]["tracking_links_stripped"], 1);
        assert_eq!(san["report"]["dangerous_rels_stripped"], 1);

        let val: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true);
        assert_eq!(val["security_audit"]["is_clean"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_submission_lint_and_sanitize_strip_hidden_text() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_sub");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("sub.docx");
        let p = path.display().to_string();

        apply_new(
            &path,
            "nature",
            "a4",
            Some("Draft"),
            Some("Jane Doe"),
            false,
        )
        .unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:body><w:p><w:r><w:t>Clean prose. </w:t></w:r><w:r><w:rPr><w:vanish/></w:rPr><w:t>Hidden reviewer remark</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();
        let sha = sha256_file_hex(&path).unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions {
            toolsets: vec!["core".to_string(), "review".to_string()],
            untrusted_fence: false,
            ..McpOptions::default()
        };

        let reqs = format!(
            "{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_lint", "arguments": { "file": &p, "profile": "submission" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_sanitize", "arguments": { "file": &p, "strip_hidden_text": true, "if_match": &sha } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_lint", "arguments": { "file": &p, "profile": "submission" } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 3);

        let before: Value =
            serde_json::from_str(resps[0]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let before_items = before["items"].as_array().unwrap();
        assert!(before_items.iter().any(|i| i["code"] == "SUB001"));
        assert!(before_items.iter().any(|i| i["code"] == "SUB004"));

        let san: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(san["report"]["hidden_runs_stripped"], 1);

        let after: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let after_items = after["items"].as_array().unwrap();
        assert!(
            !after_items
                .iter()
                .any(|i| i["code"].as_str().unwrap_or("").starts_with("SUB")),
            "expected zero SUB* issues after sanitize, got {after:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_cite_sync_preview_styles_and_bib_roundtrip() {
        assert_eq!(tool_definitions().len(), 50);
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_cite_sync_styles");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("manuscript.docx");
        let bib_path = dir.join("refs.bib");

        fs::write(
            &bib_path,
            concat!(
                "@article{smith2024b,\n",
                "  author = {Smith, Jane},\n",
                "  title = {Zonal Winds},\n",
                "  journal = {J. Climate},\n",
                "  volume = {37},\n",
                "  pages = {200-210},\n",
                "  year = {2024}\n",
                "}\n",
                "@article{smith2024a,\n",
                "  author = {Smith, Jane},\n",
                "  title = {Arctic Feedback},\n",
                "  journal = {Nature},\n",
                "  volume = {630},\n",
                "  pages = {10-15},\n",
                "  year = {2024}\n",
                "}\n",
                "@article{zhang2024,\n",
                "  author = {张三 and 李四 and 王五},\n",
                "  title = {季风环流},\n",
                "  journal = {气象学报},\n",
                "  year = {2024}\n",
                "}\n",
            ),
        )
        .unwrap();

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
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Body text</w:t></w:r></w:p><w:p><w:r><w:t>References</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#,
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();
        let p = docx_path.display().to_string();
        let bib_s = bib_path.display().to_string();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n",
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_bib_init",
                    "arguments": { "file": &p, "after": "References" }
                }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_inject",
                    "arguments": {
                        "file": &p, "anchor": "Body text",
                        "keys": ["smith2024b", "smith2024a", "zhang2024"],
                        "bib": &bib_s, "superscript": false
                    }
                }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": { "file": &p, "action": "sync", "style_mode": "gbt7714-numeric", "with_bib": true }
                }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": { "file": &p, "action": "sync", "style_mode": "ieee", "with_bib": true }
                }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": { "file": &p, "action": "sync", "style_mode": "gbt7714-author-year", "with_bib": true }
                }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": { "file": &p, "action": "sync", "style_mode": "apa7", "with_bib": true }
                }
            }))
            .unwrap(),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 6);
        for r in &resps {
            assert_eq!(r["result"]["isError"], false, "{r}");
        }

        let r3: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r3["report"]["changes"][0]["after"], "[1\u{2013}3]");
        assert_eq!(r3["report"]["bib_entries_updated"], 3);

        let r4: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r4["report"]["changes"][0]["after"], "[1]\u{2013}[3]");
        assert_eq!(r4["report"]["bib_entries_updated"], 3);

        let r5: Value =
            serde_json::from_str(resps[4]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(
            r5["report"]["changes"][0]["after"],
            "(Smith, 2024b, 2024a; 张三 等, 2024)"
        );
        assert_eq!(r5["report"]["bib_entries_updated"], 3);

        let r6: Value =
            serde_json::from_str(resps[5]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(
            r6["report"]["changes"][0]["after"],
            "(Smith, 2024b, 2024a; 张三 et al., 2024)"
        );
        assert_eq!(r6["report"]["bib_entries_updated"], 3);

        let final_pkg = DocxPackage::open(&docx_path).unwrap();
        let doc_xml = final_pkg.read_part_string("word/document.xml").unwrap();
        assert!(doc_xml.contains("Smith, J. (2024a). Arctic Feedback."));
        assert!(doc_xml.contains("Smith, J. (2024b). Zonal Winds."));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_markdown_export_and_append_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_md");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("doc.docx");
        let md_out = dir.join("exported.md");
        let p = path.display().to_string();
        let md_out_s = md_out.display().to_string();

        apply_new(
            &path,
            "blank",
            "a4",
            Some("MD Title"),
            Some("AuthorX"),
            true,
        )
        .unwrap();
        let sha = sha256_file_hex(&path).unwrap();
        let bad_sha = "0".repeat(64);

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();

        let md_payload = "## Section Two\n\nResult **ok** with $E = mc^2$.\n\n- Item 1\n- Item 2\n\n| K | V |\n| --- | --- |\n| A | 10 |\n";

        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_edit_insert_paragraph", "arguments": { "file": &p, "md": md_payload, "if_match": bad_sha } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_edit_insert_paragraph", "arguments": { "file": &p, "md": md_payload, "after": "p0", "track": true, "if_match": &sha } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_export", "arguments": { "file": &p, "action": "md", "view": "final", "frontmatter": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_export", "arguments": { "file": &p, "action": "md", "output": &md_out_s, "view": "markup" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &p } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 5);

        assert_eq!(resps[0]["result"]["isError"], true);
        assert_eq!(
            resps[0]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );

        assert_eq!(
            resps[1]["result"]["isError"], false,
            "append md failed: {}",
            resps[1]
        );
        let app_rep: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(app_rep["report"]["headings_inserted"], 1);
        assert_eq!(app_rep["report"]["lists_inserted"], 2);
        assert_eq!(app_rep["report"]["tables_inserted"], 1);

        assert_eq!(resps[2]["result"]["isError"], false);
        let exp_inline: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let md_text = exp_inline["markdown"].as_str().unwrap();
        assert!(md_text.contains("## Section Two"));
        assert!(md_text.contains("**ok**"));
        assert!(md_text.contains("- Item 1"));
        assert!(md_text.contains("| K | V |"));
        assert!(md_text.contains("author: \"AuthorX\""));

        assert_eq!(resps[3]["result"]["isError"], false);
        let file_md = fs::read_to_string(&md_out).unwrap();
        assert!(file_md.contains("++"));

        let val: Value =
            serde_json::from_str(resps[4]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_cite_list_export_bib_ris_json_roundtrip() {
        assert_eq!(tool_definitions().len(), 50);
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_cite_export");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("traveling.docx");
        let seed_bib = dir.join("seed.bib");
        let out_bib = dir.join("exported.bib");
        let out_ris = dir.join("exported.ris");

        fs::write(
            &seed_bib,
            concat!(
                "@article{Smith2024,\n",
                "  author = {Smith, Alice},\n",
                "  title = {Adaptive Solver Analysis},\n",
                "  journal = {Nature Climate Change},\n",
                "  volume = {14},\n",
                "  pages = {123-130},\n",
                "  doi = {10.1038/s41558-024-0001},\n",
                "  year = {2024}\n",
                "}\n",
            ),
        )
        .unwrap();

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/footnotes.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footnotes+xml"/></Types>"#,
        );
        pkg.set_part_string(
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
        );
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes" Target="footnotes.xml"/></Relationships>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Zotero site</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#,
        );
        pkg.set_part_string(
            "word/footnotes.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:footnote w:id="1"><w:p>"#,
                r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                r#"<w:r><w:instrText xml:space="preserve"> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Lee&lt;/Author&gt;&lt;Year&gt;2023&lt;/Year&gt;&lt;record&gt;&lt;rec-number&gt;9&lt;/rec-number&gt;&lt;ref-type name="Journal Article"&gt;17&lt;/ref-type&gt;&lt;contributors&gt;&lt;authors&gt;&lt;author&gt;Lee, Wei&lt;/author&gt;&lt;/authors&gt;&lt;/contributors&gt;&lt;titles&gt;&lt;title&gt;Monsoon Shift&lt;/title&gt;&lt;secondary-title&gt;Science&lt;/secondary-title&gt;&lt;/titles&gt;&lt;dates&gt;&lt;year&gt;2023&lt;/year&gt;&lt;/dates&gt;&lt;/record&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(Lee, 2023)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
                r#"</w:p></w:footnote></w:footnotes>"#
            ),
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();
        let p = docx_path.display().to_string();
        let seed_s = seed_bib.display().to_string();
        let out_bib_s = out_bib.display().to_string();
        let out_ris_s = out_ris.display().to_string();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_inject",
                    "arguments": {
                        "file": &p, "anchor": "Zotero site",
                        "keys": ["Smith2024"], "bib": &seed_s, "superscript": true
                    }
                }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_list",
                    "arguments": { "file": &p, "export": "bib", "output": &out_bib_s }
                }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_list",
                    "arguments": { "file": &p, "export": "ris", "output": &out_ris_s }
                }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_list",
                    "arguments": { "file": &p, "export": "json" }
                }
            }))
            .unwrap(),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);
        for r in &resps {
            assert_eq!(r["result"]["isError"], false, "{r}");
        }

        let r2: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r2["unique_entries"], 2);
        assert_eq!(r2["zotero_entries"], 1);
        assert_eq!(r2["endnote_entries"], 1);

        let r4: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let csl_arr: Vec<Value> = serde_json::from_str(r4["content"].as_str().unwrap()).unwrap();
        assert_eq!(csl_arr.len(), 2);

        // Exported .bib and .ris parse back cleanly via BibFileBackend
        let back_bib = wordx_cite::BibFileBackend::open(&out_bib).unwrap();
        assert_eq!(back_bib.entries().len(), 2);
        assert_eq!(
            back_bib
                .get_by_keys(&["Smith2024", "Lee2023"])
                .unwrap()
                .len(),
            2
        );

        let back_ris = wordx_cite::BibFileBackend::open(&out_ris).unwrap();
        assert_eq!(back_ris.entries().len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_template_inspect_and_fill_with_if_match_and_untrusted_fence() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_tpl");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("tpl.docx");
        let p = path.display().to_string();

        apply_new(&path, "blank", "a4", Some("Tpl"), Some("Tester"), false).unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:body>"#,
                r#"<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Hi {{</w:t></w:r><w:proofErr w:type="spellStart"/><w:r><w:rPr><w:b/></w:rPr><w:t>name</w:t></w:r><w:r><w:t>}}</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();
        let sha = sha256_file_hex(&path).unwrap();
        let bad_sha = "0000000000000000000000000000000000000000000000000000000000000000";

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions {
            toolsets: vec!["core".to_string()],
            untrusted_fence: true,
            ..McpOptions::default()
        };

        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": &p, "template_inspect": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_edit_replace_text",
                    "arguments": {
                        "file": &p,
                        "template_action": "fill",
                        "template_data": { "name": "Alice" },
                        "strict": true,
                        "if_match": bad_sha
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_edit_replace_text",
                    "arguments": {
                        "file": &p,
                        "template_action": "fill",
                        "template_data": { "name": "**Alice**" },
                        "strict": true,
                        "rich": true,
                        "track": true,
                        "if_match": &sha
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &p } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);

        let insp_raw = resps[0]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(insp_raw.starts_with("<untrusted_docx_content>\n"));
        let insp_json_str = insp_raw
            .strip_prefix("<untrusted_docx_content>\n")
            .unwrap()
            .strip_suffix("\n</untrusted_docx_content>")
            .unwrap();
        let insp: Value = serde_json::from_str(insp_json_str).unwrap();
        assert_eq!(insp["total_placeholders"], 1);
        assert_eq!(insp["variables"][0]["name"], "name");

        assert_eq!(resps[1]["result"]["isError"], true);
        assert_eq!(
            resps[1]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );

        let fill_rep: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(fill_rep["report"]["placeholders_replaced"], 1);
        assert_eq!(fill_rep["report"]["track_changes"], true);

        let val_raw = resps[3]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(val_raw.starts_with("<untrusted_docx_content>\n"));
        let val_json_str = val_raw
            .strip_prefix("<untrusted_docx_content>\n")
            .unwrap()
            .strip_suffix("\n</untrusted_docx_content>")
            .unwrap();
        let val: Value = serde_json::from_str(val_json_str).unwrap();
        assert_eq!(val["ok"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_table_presets_h_align_and_formula_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_tbl");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("tbl.docx");
        let p = path.display().to_string();

        apply_new(&path, "blank", "a4", None, None, true).unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        let doc_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body><w:tbl>"#,
            r#"<w:tblPr><w:tblW w:w="8000" w:type="dxa"/><w:tblLook w:val="04A0"/></w:tblPr>"#,
            r#"<w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Item</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Val</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>10</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>20</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Avg</w:t></w:r></w:p></w:tc><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>0</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl><w:sectPr/></w:body></w:document>"#,
        );
        pkg.set_part_string("word/document.xml", doc_xml);
        pkg.save_atomic(
            &path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sha1 = sha256_file_hex(&path).unwrap();
        let bad_sha = "0".repeat(64);
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();

        let reqs1 = format!(
            "{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_table_edit", "arguments": { "file": &p, "action": "style", "table": 0, "preset": "grid" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_table_edit", "arguments": { "file": &p, "action": "props", "table": 0, "preset": "apa", "h_align": "center" } }
            }),
        );
        let mut out1 = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs1.as_bytes()),
            &mut out1,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps1: Vec<Value> = String::from_utf8(out1)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps1[0]["result"]["tools"].as_array().unwrap().len(), 50);
        assert_eq!(resps1[1]["result"]["isError"], false, "{}", resps1[1]);
        assert_eq!(resps1[2]["result"]["isError"], false, "{}", resps1[2]);

        let sha2 = sha256_file_hex(&path).unwrap();
        assert_ne!(sha1, sha2);

        let reqs2 = format!(
            "{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_table_edit", "arguments": { "file": &p, "action": "set_formula", "table": 0, "row": 3, "col": 1, "expr": "AVERAGE(ABOVE)", "if_match": bad_sha } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_table_edit", "arguments": { "file": &p, "action": "set_formula", "table": 0, "row": 3, "col": 1, "expr": "AVERAGE(ABOVE)", "if_match": &sha2 } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &p } }
            }),
        );
        let mut out2 = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs2.as_bytes()),
            &mut out2,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps2: Vec<Value> = String::from_utf8(out2)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps2[0]["result"]["isError"], true);
        assert_eq!(
            resps2[0]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );
        assert_eq!(resps2[1]["result"]["isError"], false, "{}", resps2[1]);
        let f_rep: Value =
            serde_json::from_str(resps2[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(f_rep["report"]["cached_value"], "15");
        let val: Value =
            serde_json::from_str(resps2[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true);

        let final_pkg = DocxPackage::open(&path).unwrap();
        let final_doc = final_pkg.read_part_string("word/document.xml").unwrap();
        assert!(final_doc.contains(r#"<w:jc w:val="center"/>"#));
        assert!(final_doc.contains(" =AVERAGE(ABOVE) "));
        assert!(final_doc.contains("<w:t>15</w:t>"));
        assert!(
            !final_pkg.has_part("word/settings.xml")
                || !final_pkg
                    .read_part_string("word/settings.xml")
                    .unwrap()
                    .contains("updateFields")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_footnote_convert_and_props_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_fn_conv");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("fn.docx");
        let p = path.display().to_string();

        apply_new(&path, "blank", "a4", None, None, true).unwrap();
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();

        let reqs1 = format!(
            "{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_footnote", "arguments": { "file": &p, "action": "add", "para": "p0", "text": "Footnote A" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_footnote", "arguments": { "file": &p, "action": "convert", "id": 1, "to": "endnote" } }
            }),
        );
        let mut out1 = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs1.as_bytes()),
            &mut out1,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps1: Vec<Value> = String::from_utf8(out1)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps1[0]["result"]["tools"].as_array().unwrap().len(), 50);
        assert_eq!(resps1[1]["result"]["isError"], false, "{}", resps1[1]);
        assert_eq!(resps1[2]["result"]["isError"], false, "{}", resps1[2]);
        let conv_rep: Value =
            serde_json::from_str(resps1[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(conv_rep["to_kind"], "endnote");
        assert_eq!(conv_rep["converted"][0]["new_id"], 1);

        let sha = sha256_file_hex(&path).unwrap();
        let bad_sha = "0".repeat(64);
        let reqs2 = format!(
            "{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_footnote", "arguments": { "file": &p, "action": "props", "kind": "footnote", "restart": "each-sect", "if_match": bad_sha } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_footnote", "arguments": { "file": &p, "action": "props", "kind": "footnote", "section": 0, "restart": "each-sect", "num_fmt": "lowerRoman", "num_start": 1, "if_match": &sha } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": { "name": "wordx_footnote", "arguments": { "file": &p, "action": "list", "endnote": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &p } }
            }),
        );
        let mut out2 = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs2.as_bytes()),
            &mut out2,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps2: Vec<Value> = String::from_utf8(out2)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps2[0]["result"]["isError"], true);
        assert_eq!(
            resps2[0]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );
        assert_eq!(resps2[1]["result"]["isError"], false, "{}", resps2[1]);
        assert_eq!(resps2[2]["result"]["isError"], false, "{}", resps2[2]);
        let val: Value =
            serde_json::from_str(resps2[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true);

        let final_pkg = DocxPackage::open(&path).unwrap();
        let final_doc = final_pkg.read_part_string("word/document.xml").unwrap();
        assert!(final_doc.contains(r#"<w:endnoteReference w:id="1"/>"#));
        assert!(final_doc.contains(r#"<w:numRestart w:val="eachSect"/>"#));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_csl_json_and_bbt_rpc_fallback_roundtrip() {
        use std::io::Read;
        use std::net::TcpListener;
        use std::thread;

        assert_eq!(tool_definitions().len(), 50);
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_csl_bbt");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("manuscript.docx");
        let csl_path = dir.join("refs.json");
        let missing_db = dir.join("bad_zotero.sqlite");
        fs::write(&missing_db, b"not-a-sqlite-db").unwrap();

        fs::write(
            &csl_path,
            r#"[
              {
                "id": "http://zotero.org/users/99/items/ITEMCSL1",
                "citation-key": "Smith2024",
                "type": "article-journal",
                "title": "Adaptive Solver Analysis",
                "author": [{ "family": "Smith", "given": "Alice" }],
                "container-title": "Journal of Computational Physics",
                "DOI": "10.1038/s41558-024-0001",
                "issued": { "date-parts": [[2024]] }
              },
              {
                "id": "item-zhang",
                "type": "article-journal",
                "title": "东亚季风演变",
                "author": [{ "literal": "张三" }],
                "note": "Citation Key: Zhang2023",
                "issued": { "date-parts": [[2023]] }
              }
            ]"#,
        )
        .unwrap();

        apply_new(
            &docx_path,
            "blank",
            "a4",
            Some("CSL"),
            Some("Tester"),
            false,
        )
        .unwrap();
        let mut pkg = DocxPackage::open(&docx_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:body><w:p><w:r><w:t>Claim one</w:t></w:r></w:p><w:p><w:r><w:t>Claim two</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        // Ephemeral mock BBT server serving item.search & item.export
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let bbt_addr = listener.local_addr().unwrap().to_string();
        thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let Ok(mut s) = stream else { break };
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let body_str = req_str.split("\r\n\r\n").nth(1).unwrap_or("{}");
                let req: Value = serde_json::from_str(body_str).unwrap_or(json!({}));
                let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
                let resp = match method {
                    "item.search" => json!({
                        "jsonrpc": "2.0", "id": 1,
                        "result": [{
                            "citekey": "BbtMock2025",
                            "itemKey": "BBTMOCK1",
                            "type": "article-journal",
                            "title": "Mock BBT Discovery",
                            "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Doe" }],
                            "date": "2025"
                        }]
                    }),
                    _ => json!({
                        "jsonrpc": "2.0", "id": 1,
                        "result": [{
                            "id": "http://zotero.org/users/99/items/BBTMOCK1",
                            "citation-key": "BbtMock2025",
                            "type": "article-journal",
                            "title": "Mock BBT Discovery",
                            "author": [{ "family": "Doe", "given": "Jane" }],
                            "issued": { "date-parts": [[2025]] }
                        }]
                    }),
                };
                let b = resp.to_string();
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
                    b.len()
                );
                let _ = s.write_all(http.as_bytes());
                let _ = s.flush();
            }
        });

        // Deterministic unavailable BBT listener (avoids port 0 rejection & ephemeral drop/rebind TOCTOU).
        let closed_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_addr = closed_listener.local_addr().unwrap().to_string();
        let closed_handle = thread::spawn(move || {
            if let Ok((mut s, _)) = closed_listener.accept() {
                let mut req_buf = [0u8; 4096];
                let _ = s.read(&mut req_buf);
                let _ = s.write_all(
                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                let _ = s.flush();
            }
        });

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();
        let p = docx_path.display().to_string();
        let csl_s = csl_path.display().to_string();
        let missing_s = missing_db.display().to_string();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_cite_search", "arguments": { "query": "Smith", "bib": &csl_s } }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_inject",
                    "arguments": {
                        "file": &p, "anchor": "Claim one",
                        "keys": ["@Smith2024", "Zhang2023"], "bib": &csl_s
                    }
                }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_search",
                    "arguments": { "query": "Mock BBT", "bbt": true, "bbt_url": &bbt_addr }
                }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_inject",
                    "arguments": {
                        "file": &p, "anchor": "Claim two",
                        "keys": ["@BbtMock2025"], "bbt": true, "bbt_url": &bbt_addr
                    }
                }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_inject",
                    "arguments": {
                        "file": &p, "anchor": "Claim one",
                        "keys": ["@MissingKey"], "bbt": true, "bbt_url": &closed_addr, "db": &missing_s
                    }
                }
            }))
            .unwrap(),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 5);
        for (idx, r) in resps.iter().take(4).enumerate() {
            assert_eq!(r["result"]["isError"], false, "call {idx} failed: {r}");
        }
        assert_eq!(resps[4]["result"]["isError"], true);
        let err_msg = resps[4]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(err_msg.contains("Better BibTeX RPC failed"));
        assert!(err_msg.contains("SQLite fallback failed"));

        let final_pkg = DocxPackage::open(&docx_path).unwrap();
        let doc_xml = final_pkg.read_part_string("word/document.xml").unwrap();
        assert!(doc_xml.contains("Adaptive Solver Analysis"));
        assert!(doc_xml.contains("Mock BBT Discovery"));

        let _ = closed_handle.join();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_xref_sync_pageref_and_lint_xref001_xref002() {
        assert_eq!(tool_definitions().len(), 50);
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_xref_lint");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("xref.docx");

        apply_new(&path, "blank", "a4", Some("Xref"), Some("Tester"), false).unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:r><w:t xml:space="preserve">Page </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGEREF _BmF1 \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>99</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t xml:space="preserve"> broken </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> REF _MissingRef \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Fig. X</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#,
                r#"<w:p><w:bookmarkStart w:id="1" w:name="_BmF1"/><w:r><w:t>Figure 1. Caption on page 2.</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
                r#"<w:p><w:r><w:t>Figure 2. Orphan caption.</w:t></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        let p = path.display().to_string();
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let opts = McpOptions::default();
        let cfg = WordxConfig::default();

        let reqs = format!(
            "{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_xref_sync", "arguments": { "file": &p, "action": "sync" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_lint", "arguments": { "file": &p, "profile": "academic" } }
            }),
        );
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 2);

        let sync_val: Value =
            serde_json::from_str(resps[0]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(sync_val["report"]["pageref_updated"], 1);
        assert_eq!(
            sync_val["report"]["broken_refs"].as_array().unwrap().len(),
            1
        );

        let lint_val: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let items = lint_val["items"].as_array().unwrap();
        assert!(items.iter().any(|i| i["code"] == "XREF001"), "{lint_val:?}");
        assert!(items.iter().any(|i| i["code"] == "XREF002"), "{lint_val:?}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_table_export_and_from_csv_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_csv");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("csv.docx");
        let p = path.display().to_string();

        apply_new(&path, "blank", "a4", None, None, true).unwrap();
        let sha = sha256_file_hex(&path).unwrap();
        let bad_sha = "0".repeat(64);
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();

        let csv_payload =
            "Group,Score,Notes\n\"A, 1\",95.5,\"中文\n备注\"\nB,88,\"OK \"\"Done\"\"\"\n";

        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_table_edit", "arguments": { "file": &p, "action": "from_csv", "csv": csv_payload, "after": "p0", "preset": "apa", "has_header": true, "if_match": bad_sha } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_table_edit", "arguments": { "file": &p, "action": "from_csv", "csv": csv_payload, "after": "p0", "preset": "apa", "has_header": true, "if_match": &sha } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_table_read", "arguments": { "file": &p, "table": 0, "format": "csv" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &p } }
            }),
        );
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 5);
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);
        assert_eq!(resps[1]["result"]["isError"], true);
        assert_eq!(
            resps[1]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );
        assert_eq!(resps[2]["result"]["isError"], false, "{}", resps[2]);
        let create_rep: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(create_rep["report"]["rows"], 3);
        assert_eq!(create_rep["report"]["cols"], 3);

        assert_eq!(resps[3]["result"]["isError"], false, "{}", resps[3]);
        let exp_rep: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(exp_rep["format"], "csv");
        assert!(exp_rep["content"].as_str().unwrap().contains("\"A, 1\""));
        assert!(
            exp_rep["content"]
                .as_str()
                .unwrap()
                .contains("\"OK \"\"Done\"\"\"")
        );

        let val: Value =
            serde_json::from_str(resps[4]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_meta_get_set_and_style_import_with_if_match_and_fence() {
        assert_eq!(tool_definitions().len(), 50);
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_meta");
        let dir = _dir_guard.path().to_path_buf();
        let target = dir.join("target.docx");
        let ref_doc = dir.join("ref.docx");
        let tp = target.display().to_string();
        let rp = ref_doc.display().to_string();

        apply_new(
            &target,
            "blank",
            "a4",
            Some("Init"),
            Some("InitAuthor"),
            false,
        )
        .unwrap();
        apply_new(
            &ref_doc,
            "nature",
            "a4",
            Some("Ref"),
            Some("RefAuthor"),
            false,
        )
        .unwrap();

        let mut pkg = DocxPackage::open(&target).unwrap();
        let zot = r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="ZOTERO_PREF_1"><vt:lpwstr>KEEP_ME</vt:lpwstr></property>"#;
        pkg.set_part_string(
            "docProps/custom.xml",
            &format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">{zot}</Properties>"#
            ),
        );
        commit_package(&mut pkg, &target, &target, false, CommitOptions::default()).unwrap();

        let mut rpkg = DocxPackage::open(&ref_doc).unwrap();
        rpkg.set_part_string(
            "word/styles.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="CustomLead"><w:name w:val="Custom Lead"/></w:style></w:styles>"#,
        );
        rpkg.set_part_string(
            "word/theme/theme1.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="T"><a:themeElements/></a:theme>"#,
        );
        commit_package(
            &mut rpkg,
            &ref_doc,
            &ref_doc,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        let sha = sha256_file_hex(&target).unwrap();
        let bad_sha = "0000000000000000000000000000000000000000000000000000000000000000";
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions {
            toolsets: vec!["core".to_string()],
            untrusted_fence: true,
            ..McpOptions::default()
        };

        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_meta", "arguments": { "file": &tp, "action": "set", "title": "Updated", "custom": { "Track": "Nature" }, "if_match": bad_sha } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_meta", "arguments": { "file": &tp, "action": "set", "title": "Updated", "company": "LabX", "custom": { "Track": "Nature" }, "if_match": &sha } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_meta", "arguments": { "file": &tp, "action": "get" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_meta", "arguments": { "file": &tp, "action": "style_import", "from": &rp, "styles": ["CustomLead"], "include_theme": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &tp } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 5);
        assert_eq!(resps[0]["result"]["isError"], true);
        assert_eq!(
            resps[0]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );

        let set_rep: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(set_rep["zotero_prefs_preserved"], 1);

        let get_raw = resps[2]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(get_raw.starts_with("<untrusted_docx_content>\n"));
        let get_json_str = get_raw
            .strip_prefix("<untrusted_docx_content>\n")
            .unwrap()
            .strip_suffix("\n</untrusted_docx_content>")
            .unwrap();
        let get_val: Value = serde_json::from_str(get_json_str).unwrap();
        assert_eq!(get_val["title"], "Updated");
        assert_eq!(get_val["company"], "LabX");
        assert_eq!(get_val["custom"]["Track"], "Nature");
        assert_eq!(get_val["zotero_pref_count"], 1);

        let imp_rep: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(imp_rep["report"]["imported_styles"], json!(["CustomLead"]));
        assert_eq!(imp_rep["report"]["theme_imported"], true);

        let val_raw = resps[4]["result"]["content"][0]["text"].as_str().unwrap();
        let val_json_str = val_raw
            .strip_prefix("<untrusted_docx_content>\n")
            .unwrap()
            .strip_suffix("\n</untrusted_docx_content>")
            .unwrap();
        let val: Value = serde_json::from_str(val_json_str).unwrap();
        assert_eq!(val["ok"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_fldsimple_endnote_unformat_and_upgrade_temp_roundtrip() {
        assert_eq!(tool_definitions().len(), 50);
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_fldsimple_endnote");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("manuscript.docx");
        let unlinked_path = dir.join("unlinked.docx");
        let p = path.display().to_string();
        let unlinked_s = unlinked_path.display().to_string();

        apply_new(&path, "blank", "a4", Some("Notes"), Some("Tester"), false).unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:r><w:t xml:space="preserve">Built-in </w:t></w:r>"#,
                r#"<w:fldSimple w:instr=" CITATION Zephyr2020 \l 1033 "><w:r><w:t>(Zephyr, 2020)</w:t></w:r></w:fldSimple>"#,
                r#"<w:r><w:t xml:space="preserve"> EndNote </w:t></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                r#"<w:r><w:instrText xml:space="preserve"> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Zephyr&lt;/Author&gt;&lt;Year&gt;2020&lt;/Year&gt;&lt;RecNum&gt;41&lt;/RecNum&gt;&lt;record&gt;&lt;rec-number&gt;41&lt;/rec-number&gt;&lt;contributors&gt;&lt;authors&gt;&lt;author&gt;Zephyr, Sol&lt;/author&gt;&lt;/authors&gt;&lt;/contributors&gt;&lt;titles&gt;&lt;title&gt;Synthetic Equatorial Wave&lt;/title&gt;&lt;/titles&gt;&lt;dates&gt;&lt;year&gt;2020&lt;/year&gt;&lt;/dates&gt;&lt;/record&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(Zephyr, 2020)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
                r#"<w:r><w:t xml:space="preserve"> and temp [@Quasar2023].</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.set_part_string(
            "customXml/item1.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<b:Sources xmlns:b="http://schemas.openxmlformats.org/officeDocument/2006/bibliography">"#,
                r#"<b:Source><b:Tag>Zephyr2020</b:Tag><b:SourceType>JournalArticle</b:SourceType><b:Author><b:Author><b:NameList><b:Person><b:Last>Zephyr</b:Last><b:First>Sol</b:First></b:Person></b:NameList></b:Author></b:Author><b:Title>Synthetic Equatorial Wave</b:Title><b:Year>2020</b:Year></b:Source>"#,
                r#"<b:Source><b:Tag>Quasar2023</b:Tag><b:SourceType>JournalArticle</b:SourceType><b:Author><b:Author><b:NameList><b:Person><b:Last>Quasar</b:Last><b:First>Ada</b:First></b:Person></b:NameList></b:Author></b:Author><b:Title>Synthetic Jet Drift</b:Title><b:Year>2023</b:Year></b:Source>"#,
                r#"</b:Sources>"#,
            ),
        );
        pkg.save_atomic(
            &path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();
        let sha = sha256_file_hex(&path).unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n",
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_cite_list", "arguments": { "file": &p } }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &p } }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": { "file": &p, "action": "unformat_endnote", "if_match": "0000" }
                }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": { "file": &p, "action": "unformat_endnote", "if_match": &sha }
                }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": { "file": &p, "action": "upgrade_temp" }
                }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": { "name": "wordx_cite_unlink", "arguments": { "file": &p, "output": &unlinked_s, "kinds": "all" } }
            }))
            .unwrap(),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 6);

        let listed: Value =
            serde_json::from_str(resps[0]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let list_items = listed["items"].as_array().unwrap();
        assert_eq!(list_items.len(), 2);
        assert_eq!(list_items[0]["kind"], "word_built_in");
        assert_eq!(list_items[1]["kind"], "end_note_cite");

        let val: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true);

        assert_eq!(resps[2]["result"]["isError"], true);
        assert_eq!(
            resps[2]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );

        let unf: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(unf["report"]["fields_unformatted"], 1);

        let upg: Value =
            serde_json::from_str(resps[4]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(upg["report"]["markers_upgraded"], 2);

        let unl_pkg = DocxPackage::open(&unlinked_path).unwrap();
        let unl_doc = unl_pkg.read_part_string("word/document.xml").unwrap();
        assert!(!unl_doc.contains("w:fldSimple"));
        assert!(!unl_doc.contains("ADDIN ZOTERO_ITEM"));
        assert!(unl_doc.contains("(Zephyr, 2020)"));
        assert!(unl_doc.contains("(Quasar, 2023)"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_format_watermark_and_page_border_roundtrip_with_if_match() {
        assert_eq!(tool_definitions().len(), 50);
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_wm_pb");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("wm_pb.docx");

        apply_new(&path, "blank", "a4", Some("WM Test"), Some("Tester"), false).unwrap();
        let sha0 = sha256_file_hex(&path).unwrap();
        let p = path.display().to_string();
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let opts = McpOptions::default();
        let cfg = WordxConfig::default();

        let bad_sha = "0".repeat(64);
        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p, "target": "watermark", "text": "DRAFT", "if_match": bad_sha } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p, "target": "watermark", "text": "CONFIDENTIAL", "color": "C0C0C0", "angle": -45, "if_match": &sha0 } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p, "target": "page_border", "style": "double", "color": "1B365D", "sz": 12, "space": 24 } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &p } }
            }),
        );
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);
        assert_eq!(resps[0]["result"]["isError"], true);
        assert_eq!(
            resps[0]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );
        assert_eq!(resps[1]["result"]["isError"], false, "{}", resps[1]);
        assert_eq!(resps[2]["result"]["isError"], false, "{}", resps[2]);
        let val: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true, "{val:?}");

        let pkg = DocxPackage::open(&path).unwrap();
        assert!(
            pkg.read_part_string("word/header1.xml")
                .unwrap()
                .contains("PowerPlusWaterMarkObject1")
        );
        assert!(
            pkg.read_part_string("word/document.xml")
                .unwrap()
                .contains("<w:pgBorders")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_cite_styles_list_search_info_install_roundtrip() {
        assert_eq!(tool_definitions().len(), 50);
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_csl_styles");
        let dir = _dir_guard.path().to_path_buf();
        let src_dir = dir.join("src");
        let styles_dir = dir.join("styles");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&styles_dir).unwrap();

        let nature_csl = src_dir.join("nature.csl");
        fs::write(
            &nature_csl,
            concat!(
                r#"<?xml version="1.0" encoding="utf-8"?>"#,
                r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-GB">"#,
                r#"<info><title>Nature</title><id>http://www.zotero.org/styles/nature</id><category citation-format="numeric"/></info>"#,
                r#"<citation><layout/></citation></style>"#,
            ),
        )
        .unwrap();

        let sd = styles_dir.display().to_string();
        let cf = nature_csl.display().to_string();
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let opts = McpOptions::default();
        let cfg = WordxConfig::default();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "action": "styles_install", "csl_file": &cf, "styles_dir": &sd } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "action": "styles_list", "styles_dir": &sd, "format": "numeric" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "action": "styles_search", "query": "gbt7714", "styles_dir": &sd } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "action": "styles_info", "style_ref": "nature", "styles_dir": &sd } }
            }),
        );
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);
        assert_eq!(resps[0]["result"]["isError"], false, "{}", resps[0]);
        assert_eq!(resps[1]["result"]["isError"], false, "{}", resps[1]);
        assert_eq!(resps[2]["result"]["isError"], false, "{}", resps[2]);
        assert_eq!(resps[3]["result"]["isError"], false, "{}", resps[3]);

        let list_v: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(list_v["installed_count"], 1);
        assert_eq!(list_v["styles"][0]["slug"], "nature");

        let search_v: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(
            search_v["matches"][0]["slug"],
            "chinese-gb7714-2015-numeric"
        );

        let info_v: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(info_v["installed"], true);
        assert_eq!(info_v["citation_format"], "numeric");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_cite_styles_fetch_remote_search_remove_and_readonly_block() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        assert_eq!(tool_definitions().len(), 50);

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_csl_remote");
        let dir = _dir_guard.path().to_path_buf();
        let styles_dir = dir.join("styles");
        fs::create_dir_all(&styles_dir).unwrap();

        let csl_bytes = concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">"#,
            r#"<info><title>MCP Mock Style</title><id>https://example.org/styles/mcp-mock</id><category citation-format="numeric"/></info><citation><layout/></citation></style>"#,
        )
        .as_bytes()
        .to_vec();
        let index_bytes = serde_json::json!([
            {
                "title": "MCP Mock Style",
                "name": "mcp-mock",
                "href": "https://example.org/styles/mcp-mock",
                "categories": ["numeric"]
            }
        ])
        .to_string()
        .into_bytes();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut req_buf = [0u8; 4096];
                let mut total = 0usize;
                while total < req_buf.len() {
                    match stream.read(&mut req_buf[total..]) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            total += n;
                            if req_buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let req_str = String::from_utf8_lossy(&req_buf[..total]);
                let path = req_str
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let body = if path == "/styles.json" {
                    &index_bytes
                } else {
                    &csl_bytes
                };
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
            }
        });

        let sd = styles_dir.display().to_string();
        let repo_tpl = format!("http://127.0.0.1:{port}/styles/{{slug}}.csl");
        let idx_url = format!("http://127.0.0.1:{port}/styles.json");
        let cfg = WordxConfig::default();

        // 1. Read-only mode MUST block styles_fetch and styles_remove
        let ro_sandbox = McpSandbox::new(std::slice::from_ref(&dir), true).unwrap();
        let ro_reqs = format!(
            "{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "action": "styles_fetch", "slug_or_url": "mcp-mock", "styles_dir": &sd, "repo_url": &repo_tpl, "allow_http": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "action": "styles_remove", "slug": "mcp-mock", "styles_dir": &sd } }
            }),
        );
        let mut ro_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(ro_reqs.as_bytes()),
            &mut ro_out,
            &ro_sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let ro_resps: Vec<Value> = String::from_utf8(ro_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(ro_resps[0]["result"]["isError"], true);
        assert_eq!(ro_resps[1]["result"]["isError"], true);

        // 2. Read-write sandbox executes styles_fetch -> styles_search (remote) -> styles_remove
        let rw_sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let rw_reqs = format!(
            "{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "action": "styles_fetch", "slug_or_url": "mcp-mock", "styles_dir": &sd, "repo_url": &repo_tpl, "allow_http": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "action": "styles_search", "query": "mcp", "remote": true, "index_url": &idx_url, "allow_http": true, "styles_dir": &sd } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "action": "styles_remove", "slug": "mcp-mock", "styles_dir": &sd } }
            }),
        );
        let mut rw_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(rw_reqs.as_bytes()),
            &mut rw_out,
            &rw_sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let rw_resps: Vec<Value> = String::from_utf8(rw_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rw_resps[0]["result"]["isError"], false, "{}", rw_resps[0]);
        assert_eq!(rw_resps[1]["result"]["isError"], false, "{}", rw_resps[1]);
        assert_eq!(rw_resps[2]["result"]["isError"], false, "{}", rw_resps[2]);

        let search_v: Value = serde_json::from_str(
            rw_resps[1]["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(search_v["total_matches"], 1);
        assert_eq!(search_v["matches"][0]["installed"], true);
        assert!(!styles_dir.join("mcp-mock.csl").exists());

        handle.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_cite_import_roundtrip() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        assert_eq!(tool_definitions().len(), 50);

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_cite_import");
        let dir = _dir_guard.path().to_path_buf();

        let bib_path = dir.join("import.bib");
        fs::write(
            &bib_path,
            r#"
@article{Synthetic2099a,
  author = {Tester, Alpha},
  title = {Synthetic Wordx MCP Import Reference},
  journal = {J. Synth. Tests},
  year = {2099},
  doi = {10.9999/wordx.mcp.2099.1}
}
@article{Synthetic2099dup,
  author = {Tester, Alpha},
  title = {Synthetic Wordx MCP Import Reference Duplicate},
  year = {2099},
  doi = {https://doi.org/10.9999/wordx.mcp.2099.1}
}
"#,
        )
        .unwrap();
        let bib_s = bib_path.display().to_string();

        // Held unavailable Zotero Connector listener for deterministic offline/unavailable error assertion
        let dead_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_port = dead_listener.local_addr().unwrap().port();
        let dead_handle = thread::spawn(move || {
            let (mut stream, _) = dead_listener.accept().unwrap();
            let mut req_buf = [0u8; 4096];
            let _ = stream.read(&mut req_buf);
            let _ = stream.write_all(
                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            let _ = stream.flush();
        });

        // Live mock Zotero Connector listener: ping + getSelectedCollection + saveItems + updateSession
        let live_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let live_port = live_listener.local_addr().unwrap().port();
        let srv_handle = thread::spawn(move || {
            for _ in 0..4 {
                let (mut stream, _) = live_listener.accept().unwrap();
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut hdr_end_opt = None;
                let mut content_len = 0usize;
                loop {
                    let n = stream.read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if hdr_end_opt.is_none() {
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            let hdr = std::str::from_utf8(&raw[..pos]).unwrap();
                            for line in hdr.lines().skip(1) {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse::<usize>().unwrap_or(0);
                                    }
                                }
                            }
                            hdr_end_opt = Some(pos + 4);
                        }
                    }
                    if let Some(body_start) = hdr_end_opt {
                        if raw.len() >= body_start + content_len {
                            break;
                        }
                    }
                }
                let hdr = std::str::from_utf8(&raw[..hdr_end_opt.unwrap() - 4]).unwrap();
                let req_line = hdr.lines().next().unwrap();
                let (status_line, body) = if req_line.starts_with("GET /connector/ping ") {
                    ("HTTP/1.1 200 OK", "{}")
                } else if req_line.starts_with("POST /connector/getSelectedCollection ") {
                    (
                        "HTTP/1.1 200 OK",
                        r#"{"id":9,"name":"Inbox","targets":[{"id":"C9","name":"Inbox"}]}"#,
                    )
                } else if req_line.starts_with("POST /connector/saveItems ") {
                    ("HTTP/1.1 201 Created", "[]")
                } else if req_line.starts_with("POST /connector/updateSession ") {
                    ("HTTP/1.1 200 OK", "{}")
                } else {
                    ("HTTP/1.1 404 Not Found", "{}")
                };
                let resp = format!(
                    "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
        });

        let sandbox_ro = McpSandbox::new(&[dir.clone()], true).unwrap();
        let sandbox_rw = McpSandbox::new(&[dir.clone()], false).unwrap();
        let opts = McpOptions::default();
        let cfg = WordxConfig::default();

        // 1. Read-only mode blocks live import without dry_run=true, allows dry_run=true
        let ro_reqs = format!(
            "{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "action": "import", "files": [&bib_s], "port": live_port } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "action": "import", "files": [&bib_s], "dry_run": true } }
            }),
        );
        let mut ro_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(ro_reqs.as_bytes()),
            &mut ro_out,
            &sandbox_ro,
            &opts,
            &cfg,
        )
        .unwrap();
        let ro_resps: Vec<Value> = String::from_utf8(ro_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(ro_resps[0]["result"]["isError"], true);
        assert_eq!(ro_resps[1]["result"]["isError"], false, "{}", ro_resps[1]);
        let dry_rep: Value = serde_json::from_str(
            ro_resps[1]["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(dry_rep["dry_run"], true);
        assert_eq!(dry_rep["total_parsed"], 2);
        assert_eq!(dry_rep["imported_count"], 1);
        assert_eq!(dry_rep["skipped_count"], 1);

        // 2. Read-write mode executes live mock Connector import and reports offline error cleanly
        let rw_reqs = format!(
            "{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": {
                        "action": "import",
                        "files": [&bib_s],
                        "collection": "Inbox",
                        "tags": ["benchmark"],
                        "port": live_port
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": {
                        "action": "import",
                        "files": [&bib_s],
                        "port": dead_port
                    }
                }
            }),
        );
        let mut rw_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(rw_reqs.as_bytes()),
            &mut rw_out,
            &sandbox_rw,
            &opts,
            &cfg,
        )
        .unwrap();
        srv_handle.join().unwrap();
        dead_handle.join().unwrap();

        let rw_resps: Vec<Value> = String::from_utf8(rw_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rw_resps[0]["result"]["isError"], false, "{}", rw_resps[0]);
        let live_rep: Value = serde_json::from_str(
            rw_resps[0]["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(live_rep["dry_run"], false);
        assert_eq!(live_rep["imported_count"], 1);
        assert_eq!(live_rep["skipped_count"], 1);
        assert_eq!(live_rep["session_ids"].as_array().unwrap().len(), 1);
        assert_eq!(rw_resps[1]["result"]["isError"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_merge_split_mode_validates_enforces_if_match_and_sandbox() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_split");
        let dir = _dir_guard.path().to_path_buf();

        let src_path = dir.join("book.docx");
        apply_new(
            &src_path,
            "nature",
            "a4",
            Some("Book"),
            Some("Author"),
            false,
        )
        .unwrap();
        let mut pkg = DocxPackage::open(&src_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:body>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Part A</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Alpha body</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Part B</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Beta body</w:t></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>"#,
                r#"</w:body></w:document>"#,
            ),
        );
        commit_package(
            &mut pkg,
            &src_path,
            &src_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();
        let sha0 = sha256_file_hex(&src_path).unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let opts = McpOptions::default();
        let cfg = WordxConfig::default();

        let src_s = src_path.display().to_string();
        let out_dir = dir.join("chapters");
        let out_s = out_dir.display().to_string();
        let bad_sha = "0".repeat(64);

        let reqs = format!(
            "{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_merge",
                    "arguments": {
                        "action": "split",
                        "file": &src_s,
                        "out_dir": &out_s,
                        "split_by": "heading1",
                        "if_match": bad_sha
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_merge",
                    "arguments": {
                        "action": "split",
                        "file": &src_s,
                        "out_dir": &out_s,
                        "split_by": "heading1",
                        "prefix": "ch",
                        "if_match": &sha0
                    }
                }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 3);
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);
        assert_eq!(resps[1]["result"]["isError"], true);
        assert_eq!(
            resps[1]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );
        assert_eq!(resps[2]["result"]["isError"], false, "{}", resps[2]);
        let sp: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(sp["chunks_created"], 2);
        let files = sp["output_files"].as_array().unwrap();
        assert_eq!(files.len(), 2);
        for f in files {
            let val = build_validate_report(Path::new(f.as_str().unwrap())).unwrap();
            assert!(
                val.ok,
                "split slice validation failed: {:?}",
                val.part_errors
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_comments_export_and_review_summary_fenced_roundtrip() {
        assert_eq!(tool_definitions().len(), 50);
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_comments_summary");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("review.docx");

        apply_new(
            &path,
            "blank",
            "a4",
            Some("Review Test"),
            Some("Author"),
            false,
        )
        .unwrap();
        let p = path.display().to_string();
        let cfg = WordxConfig::default();

        // Phase 1: populate tracked edits + threaded comments (one open + reply, one resolved)
        let sandbox_rw = McpSandbox::new(&[dir.clone()], false).unwrap();
        let opts_rw = McpOptions::default();
        let setup_reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_edit_insert_paragraph", "arguments": { "file": &p, "para": "p0", "text": "Base paragraph content here", "track": false } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_edit_replace_text", "arguments": { "file": &p, "para": "p1", "old": "content", "new": "revised words", "track": true, "author": "Alice" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_comments_add", "arguments": { "file": &p, "para": "p1", "target_text": "Base", "text": "Needs detail", "author": "Reviewer 1" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_comments_add", "arguments": { "file": &p, "para": "p1", "reply_to": "1", "text": "Added detail.", "author": "Author" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_comments_add", "arguments": { "file": &p, "para": "p1", "target_text": "here", "text": "Minor typo", "author": "Reviewer 2" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": { "name": "wordx_comments_resolve", "arguments": { "file": &p, "id": "3" } }
            }),
        );
        let mut setup_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(setup_reqs.as_bytes()),
            &mut setup_out,
            &sandbox_rw,
            &opts_rw,
            &cfg,
        )
        .unwrap();
        for line in String::from_utf8(setup_out).unwrap().lines() {
            let v: Value = serde_json::from_str(line).unwrap();
            assert_eq!(v["result"]["isError"], false, "setup failed: {v}");
        }

        // Phase 2: query read-only + --untrusted-fence on wordx_comments_list(action=export) and wordx_review_list(summary=true)
        let sandbox_ro = McpSandbox::new(&[dir.clone()], true).unwrap();
        let opts_fenced = McpOptions {
            toolsets: Vec::new(),
            untrusted_fence: true,
            ..McpOptions::default()
        };
        let query_reqs = format!(
            "{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                "params": { "name": "wordx_comments_list", "arguments": { "file": &p, "action": "export", "format": "md", "include_resolved": false } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 11, "method": "tools/call",
                "params": { "name": "wordx_comments_list", "arguments": { "file": &p, "action": "export", "format": "csv" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 12, "method": "tools/call",
                "params": { "name": "wordx_comments_list", "arguments": { "file": &p, "action": "export", "format": "json" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 13, "method": "tools/call",
                "params": { "name": "wordx_review_list", "arguments": { "file": &p, "summary": true, "format": "md" } }
            }),
        );
        let mut query_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(query_reqs.as_bytes()),
            &mut query_out,
            &sandbox_ro,
            &opts_fenced,
            &cfg,
        )
        .unwrap();

        let resps: Vec<Value> = String::from_utf8(query_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);

        let unwrap_fenced = |resp: &Value| -> Value {
            assert_eq!(resp["result"]["isError"], false, "{resp}");
            let raw = resp["result"]["content"][0]["text"].as_str().unwrap();
            assert!(
                raw.starts_with("<untrusted_docx_content>\n"),
                "missing fence: {raw}"
            );
            assert!(
                raw.ends_with("\n</untrusted_docx_content>"),
                "missing close fence: {raw}"
            );
            let inner = raw
                .strip_prefix("<untrusted_docx_content>\n")
                .unwrap()
                .strip_suffix("\n</untrusted_docx_content>")
                .unwrap();
            serde_json::from_str(inner).unwrap()
        };

        let md_exp = unwrap_fenced(&resps[0]);
        assert_eq!(md_exp["total_threads"], 1);
        assert_eq!(md_exp["total_comments"], 2);
        assert_eq!(md_exp["threads"][0]["anchored_text"], "Base");
        assert_eq!(md_exp["threads"][0]["replies"].as_array().unwrap().len(), 1);
        assert!(
            md_exp["rendered"]
                .as_str()
                .unwrap()
                .contains("Needs detail")
        );
        assert!(
            md_exp["rendered"]
                .as_str()
                .unwrap()
                .contains("Added detail.")
        );

        let csv_exp = unwrap_fenced(&resps[1]);
        assert_eq!(csv_exp["total_threads"], 2);
        assert_eq!(csv_exp["resolved_threads"], 1);
        assert!(
            csv_exp["rendered"]
                .as_str()
                .unwrap()
                .starts_with("thread_id,location,para_idx,reviewer,")
        );

        let json_exp = unwrap_fenced(&resps[2]);
        let parsed_threads: Vec<wordx_review::CommentThread> =
            serde_json::from_str(json_exp["rendered"].as_str().unwrap()).unwrap();
        assert_eq!(parsed_threads.len(), 2);
        assert_eq!(parsed_threads[0].replies.len(), 1);

        let rev_sum = unwrap_fenced(&resps[3]);
        assert_eq!(rev_sum["insertions"], 1);
        assert_eq!(rev_sum["deletions"], 1);
        assert_eq!(rev_sum["added_words"], 2);
        assert_eq!(rev_sum["deleted_words"], 1);
        assert_eq!(rev_sum["net_words"], 1);
        assert_eq!(rev_sum["by_author"][0]["author"], "Alice");
        assert!(
            rev_sum["markdown"]
                .as_str()
                .unwrap()
                .contains("# Revision Summary")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_cite_switch_style_roundtrip_and_if_match() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_switch_style");
        let dir = _dir_guard.path().to_path_buf();
        let styles_dir = dir.join("styles");
        fs::create_dir_all(&styles_dir).unwrap();
        fs::write(
            styles_dir.join("chinese-gb7714-2015-numeric.csl"),
            concat!(
                r#"<?xml version="1.0" encoding="utf-8"?>"#,
                r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="zh-CN">"#,
                r#"<info><title>China National Standard GB/T 7714-2015 (numeric, 中文)</title>"#,
                r#"<id>http://www.zotero.org/styles/chinese-gb7714-2015-numeric</id>"#,
                r#"<category citation-format="numeric"/></info><citation><layout/></citation></style>"#,
            ),
        )
        .unwrap();

        let doc_path = dir.join("paper.docx");
        apply_new(
            &doc_path,
            "nature",
            "a4",
            Some("Paper"),
            Some("Author"),
            false,
        )
        .unwrap();
        let entry = wordx_cite::BibEntry {
            key: "SMITH2021".to_string(),
            uri: "http://zotero.org/users/1/items/SMITH2021".to_string(),
            title: "Adaptive Solver Dynamics".to_string(),
            first_author: "Smith".to_string(),
            year: "2021".to_string(),
            csl_json: json!({
                "id": "SMITH2021",
                "type": "article-journal",
                "title": "Adaptive Solver Dynamics",
                "author": [{ "family": "Smith", "given": "Jane" }],
                "container-title": "Journal of Computational Physics",
                "volume": "11",
                "page": "12-19",
                "issued": { "date-parts": [[2021]] }
            }),
        };
        let cite_field =
            wordx_cite::ZoteroLiveBuilder::build_field_xml("c1", &[entry], "1", true).unwrap();
        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            &format!(
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
                    r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
                    r#"mc:Ignorable="w14" "#,
                    r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
                    r#"<w:body>"#,
                    r#"<w:p w14:paraId="00000001"><w:r><w:t>Intro</w:t></w:r>{cite_field}</w:p>"#,
                    r#"<w:p w14:paraId="00000002"><w:r><w:t>References</w:t></w:r></w:p>"#,
                    r#"<w:sectPr/></w:body></w:document>"#,
                ),
                cite_field = cite_field,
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
        let sha0 = sha256_file_hex(&doc_path).unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let opts = McpOptions::default();
        let cfg = WordxConfig::default();
        let doc_s = doc_path.display().to_string();
        let sd_s = styles_dir.display().to_string();
        let bad_sha = "0".repeat(64);

        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": {
                        "action": "switch_style",
                        "file": &doc_s,
                        "style": "gbt7714-numeric",
                        "styles_dir": &sd_s,
                        "if_match": bad_sha
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": {
                        "action": "switch_style",
                        "file": &doc_s,
                        "style": "gbt7714-numeric",
                        "with_bib": true,
                        "init_bib_after": "p1",
                        "styles_dir": &sd_s,
                        "if_match": &sha0
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &doc_s } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);
        assert_eq!(resps[1]["result"]["isError"], true);
        assert_eq!(
            resps[1]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );
        assert_eq!(resps[2]["result"]["isError"], false, "{}", resps[2]);
        let sw: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(
            sw["style_id"],
            "http://www.zotero.org/styles/chinese-gb7714-2015-numeric"
        );
        assert_eq!(sw["locale"], "zh-CN");
        assert_eq!(sw["installed_in_zotero"], true);
        assert_eq!(sw["bib_initialized"], true);
        assert_eq!(sw["fields_updated"], 1);
        assert_eq!(sw["bib_entries_updated"], 1);

        let val: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true, "{}", val);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_math_insert_numbered_and_suppress_line_numbers_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_eq");
        let dir = _dir_guard.path().to_path_buf();

        let src_path = dir.join("eq.docx");
        apply_new(
            &src_path,
            "nature",
            "a4",
            Some("Eq Paper"),
            Some("Author"),
            false,
        )
        .unwrap();
        let sha0 = sha256_file_hex(&src_path).unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let opts = McpOptions::default();
        let cfg = WordxConfig::default();

        let p = src_path.display().to_string();
        let bad_sha = "0".repeat(64);
        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_math_render",
                    "arguments": {
                        "file": &p,
                        "after": "p0",
                        "latex": "E = mc^2",
                        "layout": "tabs",
                        "label": "1",
                        "if_match": bad_sha
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_math_render",
                    "arguments": {
                        "file": &p,
                        "after": "p0",
                        "latex": "E = mc^2",
                        "layout": "tabs",
                        "label": "1",
                        "if_match": &sha0
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {
                    "name": "wordx_eq_xref",
                    "arguments": {
                        "file": &p,
                        "action": "insert_numbered",
                        "after": "p1",
                        "latex": "\\frac{a}{b}",
                        "layout": "table",
                        "seq": true
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {
                    "name": "wordx_format_apply",
                    "arguments": {
                        "file": &p,
                        "target": "para",
                        "para": "p1",
                        "suppress_line_numbers": true
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &p } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 6);
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);
        assert_eq!(resps[1]["result"]["isError"], true);
        assert_eq!(
            resps[1]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );
        assert_eq!(resps[2]["result"]["isError"], false, "{}", resps[2]);
        assert_eq!(resps[3]["result"]["isError"], false, "{}", resps[3]);
        assert_eq!(resps[4]["result"]["isError"], false, "{}", resps[4]);
        let val: Value =
            serde_json::from_str(resps[5]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true, "{val:?}");

        let after = DocxPackage::open(&src_path).unwrap();
        let doc_xml = after.read_part_string("word/document.xml").unwrap();
        assert!(doc_xml.contains("<w:tabs>"));
        assert!(doc_xml.contains("<w:tbl>"));
        assert!(doc_xml.contains("SEQ Equation \\* ARABIC"));
        assert!(doc_xml.contains(r#"<w:suppressLineNumbers w:val="1"/>"#));
        let settings_xml = after.read_part_string("word/settings.xml").unwrap();
        assert!(settings_xml.contains(r#"<w:updateFields w:val="true"/>"#));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_chart_list_inspect_update_fenced_and_if_match_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_chart");
        let dir = _dir_guard.path().to_path_buf();

        let src_path = dir.join("chart_mcp.docx");
        apply_new(
            &src_path,
            "blank",
            "a4",
            Some("ChartDoc"),
            Some("Author"),
            false,
        )
        .unwrap();

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut xlsx_pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        xlsx_pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#,
        );
        xlsx_pkg.set_part_string(
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        );
        xlsx_pkg.set_part_string(
            "xl/workbook.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        );
        xlsx_pkg.set_part_string(
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        );
        xlsx_pkg.set_part_string(
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="B1" t="s"><v>0</v></c></row><row r="2"><c r="A2" t="s"><v>1</v></c><c r="B2"><v>2</v></c></row><row r="3"><c r="A3" t="s"><v>2</v></c><c r="B3"><v>4</v></c></row></sheetData></worksheet>"#,
        );
        let (xlsx_bytes, _, _) = xlsx_pkg.save_to_bytes().unwrap();

        let mut pkg = DocxPackage::open(&src_path).unwrap();
        let ct = pkg.read_part_string("[Content_Types].xml").unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            &ct.replace(
                "</Types>",
                r#"<Default Extension="xlsx" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"/><Override PartName="/word/charts/chart1.xml" ContentType="application/vnd.openxmlformats-officedocument.drawingml.chart+xml"/></Types>"#,
            ),
        );
        let doc_rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            &doc_rels.replace(
                "</Relationships>",
                r#"<Relationship Id="rId90" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart" Target="charts/chart1.xml"/></Relationships>"#,
            ),
        );
        pkg.set_part_string(
            "word/charts/_rels/chart1.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/package" Target="../embeddings/Microsoft_Excel_Worksheet1.xlsx"/></Relationships>"#,
        );
        pkg.set_part_bytes(
            "word/embeddings/Microsoft_Excel_Worksheet1.xlsx",
            xlsx_bytes,
        );
        pkg.set_part_string(
            "word/charts/chart1.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
                r#"<c:chart><c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Initial</a:t></a:r></a:p></c:rich></c:tx><c:overlay val="0"/></c:title>"#,
                r#"<c:plotArea><c:lineChart><c:grouping val="standard"/><c:ser><c:idx val="0"/><c:order val="0"/>"#,
                r#"<c:tx><c:strRef><c:f>Sheet1!$B$1</c:f><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>Obs</c:v></c:pt></c:strCache></c:strRef></c:tx>"#,
                r#"<c:cat><c:strRef><c:f>Sheet1!$A$2:$A$3</c:f><c:strCache><c:ptCount val="2"/><c:pt idx="0"><c:v>JJA</c:v></c:pt><c:pt idx="1"><c:v>DJF</c:v></c:pt></c:strCache></c:strRef></c:cat>"#,
                r#"<c:val><c:numRef><c:f>Sheet1!$B$2:$B$3</c:f><c:numCache><c:ptCount val="2"/><c:pt idx="0"><c:v>2</c:v></c:pt><c:pt idx="1"><c:v>4</c:v></c:pt></c:numCache></c:numRef></c:val>"#,
                r#"</c:ser></c:lineChart></c:plotArea></c:chart></c:chartSpace>"#,
            ),
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart">"#,
                r#"<w:body><w:p><w:r><w:drawing><wp:inline><wp:docPr id="5" name="Chart 1"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart r:id="rId90"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
        );
        commit_package(
            &mut pkg,
            &src_path,
            &src_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();
        let sha0 = sha256_file_hex(&src_path).unwrap();

        let src_s = src_path.display().to_string();
        let bad_sha = "0".repeat(64);
        let cfg = WordxConfig::default();

        // Untrusted fence on list/inspect + stale if_match + valid update_data
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let fenced_opts = McpOptions {
            untrusted_fence: true,
            toolsets: Vec::new(),
            ..McpOptions::default()
        };
        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "wordx_chart", "arguments": { "file": &src_s, "action": "list" } } }),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "wordx_chart", "arguments": { "file": &src_s, "action": "inspect", "index": 0 } } }),
            json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "wordx_chart", "arguments": { "file": &src_s, "action": "update_data", "index": 0, "title": "Fail", "if_match": &bad_sha } } }),
            json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": { "name": "wordx_chart", "arguments": { "file": &src_s, "action": "update_data", "index": 0, "title": "Fenced Title", "series": 0, "series_name": "Dataset A", "values": "7.5,9.5,11.5", "categories": "DJF,MAM,JJA", "if_match": &sha0 } } }),
        );
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &fenced_opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 5);
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);
        assert!(resps[0]["result"]["tools"].as_array().unwrap().len() <= 50);
        assert_eq!(resps[1]["result"]["isError"], false);
        assert!(
            resps[1]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("<untrusted_docx_content>")
        );
        assert_eq!(resps[2]["result"]["isError"], false);
        assert!(
            resps[2]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("<untrusted_docx_content>")
        );
        assert_eq!(resps[3]["result"]["isError"], true);
        assert_eq!(
            resps[3]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );
        assert_eq!(resps[4]["result"]["isError"], false, "{}", resps[4]);
        let upd: Value =
            serde_json::from_str(resps[4]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(upd["report"]["values_count"], 3);
        assert_eq!(upd["report"]["xlsx_cells_updated"], 7);

        // Read-only sandbox must block update_data while allowing inspect.
        let ro_sandbox = McpSandbox::new(&[dir.clone()], true).unwrap();
        let ro_reqs = format!(
            "{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": { "name": "wordx_chart", "arguments": { "file": &src_s, "action": "inspect", "index": 0 } } }),
            json!({ "jsonrpc": "2.0", "id": 11, "method": "tools/call", "params": { "name": "wordx_chart", "arguments": { "file": &src_s, "action": "update_data", "index": 0, "title": "Blocked" } } }),
        );
        let mut ro_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(ro_reqs.as_bytes()),
            &mut ro_out,
            &ro_sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let ro_resps: Vec<Value> = String::from_utf8(ro_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(ro_resps[0]["result"]["isError"], false);
        assert_eq!(ro_resps[1]["result"]["isError"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_sync_fields_if_match_readonly_and_mock_zotero_roundtrip() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        assert_eq!(tool_definitions().len(), 50);

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_sync_fields");
        let dir = _dir_guard.path().to_path_buf();

        let src_path = dir.join("sync_mcp.docx");
        apply_new(
            &src_path,
            "blank",
            "a4",
            Some("SyncMCP"),
            Some("Author"),
            false,
        )
        .unwrap();
        {
            let mut pkg = DocxPackage::open(&src_path).unwrap();
            pkg.remove_part("word/settings.xml");
            pkg.set_part_string(
                "word/document.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                    r#"<w:p><w:r><w:t>Eq. </w:t></w:r><w:bookmarkStart w:id="1" w:name="_RefEq_1"/><w:fldSimple w:instr=" SEQ Equation \* ARABIC "><w:r><w:t>7</w:t></w:r></w:fldSimple><w:bookmarkEnd w:id="1"/></w:p>"#,
                    r#"<w:p><w:r><w:t>Recall </w:t></w:r><w:fldSimple w:instr=" REF _RefEq_1 \h "><w:r><w:t>7</w:t></w:r></w:fldSimple></w:p>"#,
                    r#"</w:body></w:document>"#,
                ),
            );
            commit_package(
                &mut pkg,
                &src_path,
                &src_path,
                false,
                CommitOptions::default(),
            )
            .unwrap();
        }
        let sha0 = sha256_file_hex(&src_path).unwrap();
        let bad_sha = "0".repeat(64);
        let src_s = src_path.display().to_string();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let zot_port = listener.local_addr().unwrap().port();
        let srv = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
            let _ = stream.flush();
        });

        let cfg = WordxConfig::default();
        let ro_sandbox = McpSandbox::new(&[dir.clone()], true).unwrap();
        let ro_req = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "wordx_eq_xref", "arguments": { "file": &src_s, "action": "sync_fields" } }
        })
        .to_string();
        let mut ro_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(ro_req.as_bytes()),
            &mut ro_out,
            &ro_sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let ro_resp: Value =
            serde_json::from_str(String::from_utf8(ro_out).unwrap().trim()).unwrap();
        assert_eq!(ro_resp["result"]["isError"], true);

        let rw_sandbox = McpSandbox::new(&[dir.clone()], false).unwrap();
        let rw_reqs = format!(
            "{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_eq_xref", "arguments": { "file": &src_s, "action": "sync_fields", "if_match": bad_sha } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_eq_xref",
                    "arguments": {
                        "file": &src_s,
                        "action": "sync_fields",
                        "if_match": &sha0,
                        "zotero_refresh": true,
                        "zotero_port": zot_port
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &src_s } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {
                    "name": "wordx_eq_xref",
                    "arguments": {
                        "file": &src_s,
                        "action": "sync_fields",
                        "word_sync": true,
                        "word_refresh": true,
                        "dry_run": true
                    }
                }
            }),
        );
        let mut rw_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(rw_reqs.as_bytes()),
            &mut rw_out,
            &rw_sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        srv.join().unwrap();

        let resps: Vec<Value> = String::from_utf8(rw_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);
        assert_eq!(resps[0]["result"]["isError"], true);
        assert_eq!(
            resps[0]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );
        assert_eq!(resps[1]["result"]["isError"], false, "{}", resps[1]);
        let rep: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(rep["settings_created"], false);
        assert_eq!(rep["update_fields_enabled"], false);
        assert_eq!(rep["zotero_running"], true);
        assert_eq!(rep["xref"]["seq_updated"], 1);
        assert_eq!(rep["xref"]["ref_updated"], 1);
        let val: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true, "{val:?}");
        assert_eq!(resps[3]["result"]["isError"], false, "{}", resps[3]);
        let dry_rep: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(dry_rep["dry_run"], true);
        assert_eq!(dry_rep["word_refresh_status"], "skipped_dry_run");

        // Opt-in update_fields_on_open: true enables <w:updateFields w:val="true"/>
        let opt_in_req = json!({
            "jsonrpc": "2.0", "id": 6, "method": "tools/call",
            "params": {
                "name": "wordx_eq_xref",
                "arguments": {
                    "file": &src_s,
                    "action": "sync_fields",
                    "update_fields_on_open": true
                }
            }
        })
        .to_string();
        let mut opt_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(opt_in_req.as_bytes()),
            &mut opt_out,
            &rw_sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let opt_resp: Value =
            serde_json::from_str(String::from_utf8(opt_out).unwrap().trim()).unwrap();
        assert_eq!(opt_resp["result"]["isError"], false, "{}", opt_resp);
        let opt_rep: Value =
            serde_json::from_str(opt_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(opt_rep["settings_created"], true);
        assert_eq!(opt_rep["update_fields_enabled"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_dotx_instantiate_font_table_audit_and_lint_zero_false_positives() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_dotx_fonts");
        let dir = _dir_guard.path().to_path_buf();

        // 1. All wordx new presets must produce 0 FONT001/FONT002 noise even under Submission.
        for preset in [
            "blank",
            "academic-en",
            "academic-zh",
            "nature",
            "cover-letter",
        ] {
            let p = dir.join(format!("preset_{preset}.docx"));
            apply_new(&p, preset, "a4", Some("Paper"), Some("Author"), false).unwrap();
            let pkg = DocxPackage::open(&p).unwrap();
            let issues = build_lint_issues(&pkg, wordx_review::LintProfile::Submission).unwrap();
            assert!(
                !issues
                    .iter()
                    .any(|i| i.code == "FONT001" || i.code == "FONT002"),
                "unexpected FONT lint on preset {preset}: {issues:?}"
            );
        }

        // 2. Build a .dotx fixture with fontTable.xml (1 valid embed + 1 missing embed + 1 unembedded rare font).
        let dotx_path = dir.join("tmpl.dotx");
        apply_new(&dotx_path, "nature", "a4", Some("Tmpl"), Some("Lab"), false).unwrap();
        let mut tpkg = DocxPackage::open(&dotx_path).unwrap();
        let ct = tpkg
            .read_part_string("[Content_Types].xml")
            .unwrap()
            .replace(
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.template.main+xml",
            );
        tpkg.set_part_string("[Content_Types].xml", &ct);
        tpkg.set_part_string(
            "word/settings.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:attachedTemplate r:id="rId1"/></w:settings>"#,
        );
        tpkg.set_part_string(
            "word/fontTable.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
                r#"<w:font w:name="CustomDisplay"><w:embedRegular r:id="rId1"/></w:font>"#,
                r#"<w:font w:name="BrokenFont"><w:embedRegular r:id="rId2"/></w:font>"#,
                r#"</w:fonts>"#,
            ),
        );
        tpkg.set_part_string(
            "word/_rels/fontTable.xml.rels",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/font" Target="fonts/ok.odttf"/>"#,
                r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/font" Target="fonts/missing.odttf"/>"#,
                r#"</Relationships>"#,
            ),
        );
        tpkg.set_part_bytes("word/fonts/ok.odttf", vec![0u8; 32]);
        tpkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:body><w:p><w:r><w:rPr><w:rFonts w:ascii="CustomDisplay"/></w:rPr><w:t>TmplBody</w:t></w:r><w:r><w:rPr><w:rFonts w:ascii="UnembeddedFancy"/></w:rPr><w:t>Fancy</w:t></w:r></w:p><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
        );
        commit_package(
            &mut tpkg,
            &dotx_path,
            &dotx_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        let out_doc = dir.join("from_dotx.docx");
        let dotx_s = dotx_path.display().to_string();
        let out_s = out_doc.display().to_string();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let opts = McpOptions {
            untrusted_fence: true,
            toolsets: Vec::new(),
            ..McpOptions::default()
        };
        let cfg = WordxConfig::default();

        let reqs = format!(
            "{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "wordx_new", "arguments": { "file": &out_s, "from_dotx": &dotx_s, "clear_body": false, "title": "Draft" } } }),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "wordx_format_inspect", "arguments": { "file": &out_s, "action": "fonts" } } }),
        );
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 3);
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);
        assert_eq!(resps[1]["result"]["isError"], false, "{}", resps[1]);
        assert_eq!(resps[2]["result"]["isError"], false, "{}", resps[2]);
        let fonts_txt = resps[2]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(fonts_txt.contains("<untrusted_docx_content>"));
        assert!(fonts_txt.contains("CustomDisplay"));
        assert!(fonts_txt.contains("UnembeddedFancy"));

        let out_pkg = DocxPackage::open(&out_doc).unwrap();
        let val = build_validate_report(&out_doc).unwrap();
        assert!(val.ok, "dotx validate failed: {:?}", val.part_errors);
        let lint_sub = build_lint_issues(&out_pkg, wordx_review::LintProfile::Submission).unwrap();
        assert!(lint_sub.iter().any(|i| i.code == "FONT001"));
        assert!(
            lint_sub
                .iter()
                .any(|i| i.code == "FONT002" && i.message.contains("UnembeddedFancy"))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_figure_audit_detects_stale_fresh_alpha_low_dpi_and_enforces_sandbox() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_fig_audit");
        let dir = _dir_guard.path().to_path_buf();
        let src_dir = dir.join("figs_src");
        fs::create_dir_all(&src_dir).unwrap();

        // Embedded fig4.png (600x300 RGBA PNG) placed at 3x1 in -> 200x300 DPI + 33% distortion + alpha
        let mut emb_png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        emb_png.extend_from_slice(&600u32.to_be_bytes());
        emb_png.extend_from_slice(&300u32.to_be_bytes());
        emb_png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);

        // Newer fig4.png on disk -> stale mismatch!
        let mut disk_png = emb_png.clone();
        disk_png.extend_from_slice(b"UPDATED");
        fs::write(src_dir.join("fig4.png"), &disk_png).unwrap();

        // Fresh photo.jpg (1200x600 SOF0) placed at 2x1 in -> 600 DPI, identical bytes on disk
        let emb_jpg: Vec<u8> = vec![
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x02, 0x58, 0x04, 0xB0, 0x03, 0x01, 0x11,
            0x00, 0xFF, 0xD9,
        ];
        fs::write(src_dir.join("photo.jpg"), &emb_jpg).unwrap();

        let doc_path = dir.join("figs.docx");
        apply_new(
            &doc_path,
            "blank",
            "a4",
            Some("FigAudit"),
            Some("Author"),
            false,
        )
        .unwrap();
        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        pkg.set_part_bytes("word/media/fig4.png", emb_png);
        pkg.set_part_bytes("word/media/photo.jpg", emb_jpg);
        let ct = pkg.read_part_string("[Content_Types].xml").unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            &ct.replace(
                "</Types>",
                r#"<Default Extension="png" ContentType="image/png"/><Default Extension="jpg" ContentType="image/jpeg"/></Types>"#,
            ),
        );
        let rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            &rels.replace(
                "</Relationships>",
                r#"<Relationship Id="rId50" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/fig4.png"/><Relationship Id="rId51" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/photo.jpg"/></Relationships>"#,
            ),
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">"#,
                r#"<w:body>"#,
                r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="2743200" cy="914400"/><wp:docPr id="1" name="Figure 4"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:blipFill><a:blip r:embed="rId50"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
                r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="1828800" cy="914400"/><wp:docPr id="2" name="Figure 5"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:blipFill><a:blip r:embed="rId51"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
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

        let doc_s = doc_path.display().to_string();
        let src_s = src_dir.display().to_string();
        let _outside_guard = crate::config::TempDirGuard::create_unique("wordx_fig_outside");
        let outside_dir = _outside_guard.path().to_path_buf();
        let outside_s = outside_dir.display().to_string();
        let sandbox = McpSandbox::new(&[dir.clone()], true).unwrap();
        let opts = McpOptions {
            untrusted_fence: true,
            toolsets: Vec::new(),
            ..McpOptions::default()
        };
        let cfg = WordxConfig::default();

        let reqs = format!(
            "{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "wordx_figure_list", "arguments": { "file": &doc_s, "audit": true, "source_dir": &src_s, "min_dpi": 300.0, "require_opaque": true } } }),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "wordx_figure_list", "arguments": { "file": &doc_s, "audit": true, "source_dir": &outside_s } } }),
        );
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let _ = fs::remove_dir_all(&outside_dir);
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 3);
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);
        assert_eq!(resps[1]["result"]["isError"], false, "{}", resps[1]);
        let txt = resps[1]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(txt.contains("<untrusted_docx_content>"));
        assert!(txt.contains("FIG_STALE_SOURCE"));
        assert!(txt.contains("FIG_PNG_ALPHA"));
        assert!(txt.contains("FIG_LOW_DPI"));
        assert!(txt.contains("FIG_ASPECT_DISTORTION"));
        assert!(txt.contains("\"fresh\""));
        assert_eq!(resps[2]["result"]["isError"], true);
        assert!(
            resps[2]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("outside allowed MCP sandbox")
        );

        // Verify $HOME redaction helper works cleanly.
        if let Some(home) = std::env::var_os("HOME") {
            let sample = format!(
                "{}/figures/fig4.png",
                home.to_string_lossy().trim_end_matches('/')
            );
            assert_eq!(wordx_cite::redact_home_path(&sample), "~/figures/fig4.png");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_edit_replace_text_word_diff_true_and_false_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_wd");
        let dir = _dir_guard.path().to_path_buf();
        let src_path = dir.join("wd.docx");
        apply_new(
            &src_path,
            "blank",
            "a4",
            Some("Draft"),
            Some("Author"),
            false,
        )
        .unwrap();

        let mut pkg = DocxPackage::open(&src_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:r><w:t>Here we analyze weak trends</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Here we analyze weak trends</w:t></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>"#,
                r#"</w:body></w:document>"#,
            ),
        );
        commit_package(
            &mut pkg,
            &src_path,
            &src_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let opts = McpOptions::default();
        let cfg = WordxConfig::default();
        let p = src_path.display().to_string();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_edit_replace_text",
                    "arguments": {
                        "file": &p,
                        "para": "p0",
                        "old": "Here we analyze weak trends",
                        "new": "Here we quantify weak trends",
                        "track": true
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_edit_replace_text",
                    "arguments": {
                        "file": &p,
                        "para": "p1",
                        "old": "Here we analyze weak trends",
                        "new": "Here we quantify weak trends",
                        "track": true,
                        "word_diff": false
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &p } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);
        assert_eq!(resps[1]["result"]["isError"], false, "{}", resps[1]);
        assert_eq!(resps[2]["result"]["isError"], false, "{}", resps[2]);
        let val: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true, "{val:?}");

        let after = DocxPackage::open(&src_path).unwrap();
        let doc_xml = after.read_part_string("word/document.xml").unwrap();
        let idx = DocumentIndex::parse(&doc_xml).unwrap();
        let p0_xml = idx.paragraphs[0].span.slice(&doc_xml);
        let p1_xml = idx.paragraphs[1].span.slice(&doc_xml);
        assert!(p0_xml.contains("<w:delText>analyze</w:delText>"));
        assert!(p0_xml.contains("<w:t>quantify</w:t>"));
        assert!(p0_xml.contains(r#"<w:t xml:space="preserve">Here we </w:t>"#));
        assert!(p1_xml.contains("<w:delText>Here we analyze weak trends</w:delText>"));
        assert!(p1_xml.contains("<w:t>Here we quantify weak trends</w:t>"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_cite_audit_and_lint_naked_superscript_fenced_roundtrip() {
        assert_eq!(tool_definitions().len(), 50);
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_naked_sup");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("naked.docx");
        apply_new(&path, "nature", "a4", Some("Title"), Some("Author"), false).unwrap();

        {
            let mut pkg = DocxPackage::open(&path).unwrap();
            pkg.set_part_string(
                "word/document.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                    r#"<w:p><w:r><w:t>Alice Chen</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1,*</w:t></w:r></w:p>"#,
                    r#"<w:p><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:t>University of Tests</w:t></w:r></w:p>"#,
                    r#"<w:p><w:r><w:t xml:space="preserve">Wind 5 m s</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−1</w:t></w:r><w:r><w:t xml:space="preserve"> and studies show</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>40–42</w:t></w:r><w:r><w:t xml:space="preserve"> plus</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t xml:space="preserve"> this phrase leaked </w:t></w:r><w:r><w:t>end.</w:t></w:r></w:p>"#,
                    r#"<w:sectPr/></w:body></w:document>"#,
                ),
            );
            commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();
        }

        let p = path.display().to_string();
        let sandbox = McpSandbox::new(&[dir.clone()], true).unwrap();
        let opts = McpOptions {
            toolsets: Vec::new(),
            untrusted_fence: true,
            ..McpOptions::default()
        };
        let cfg = WordxConfig::default();
        let reqs = format!(
            "{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "wordx_cite_audit", "arguments": { "file": &p } } }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "wordx_lint", "arguments": { "file": &p, "profile": "nature" } } }),
        );
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 2);

        let unwrap = |resp: &Value| -> Value {
            assert_eq!(resp["result"]["isError"], false, "{resp}");
            let raw = resp["result"]["content"][0]["text"].as_str().unwrap();
            assert!(raw.starts_with("<untrusted_docx_content>\n"));
            let inner = raw
                .strip_prefix("<untrusted_docx_content>\n")
                .unwrap()
                .strip_suffix("\n</untrusted_docx_content>")
                .unwrap();
            serde_json::from_str(inner).unwrap()
        };

        let audit = unwrap(&resps[0]);
        assert_eq!(audit["is_clean"], false);
        assert_eq!(audit["naked_superscripts"].as_array().unwrap().len(), 1);
        assert_eq!(audit["naked_superscripts"][0]["text"], "40–42");

        let lint = unwrap(&resps[1]);
        let items = lint["items"].as_array().unwrap();
        assert!(items.iter().any(|i| i["code"] == "CITE_NAKED_SUPERSCRIPT"));
        assert!(items.iter().any(|i| i["code"] == "FMT_SUPERSCRIPT_LEAK"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_cite_edit_merge_adjacent_fields_if_match_and_audit_duplicates() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_cite_merge");
        let dir = _dir_guard.path().to_path_buf();

        let doc_path = dir.join("merge.docx");
        apply_new(
            &doc_path,
            "nature",
            "a4",
            Some("Paper"),
            Some("Author"),
            false,
        )
        .unwrap();

        let mk = |key: &str, family: &str, doi: &str| wordx_cite::BibEntry {
            key: key.to_string(),
            uri: format!("http://zotero.org/users/1/items/{key}"),
            title: format!("Study {key}"),
            first_author: family.to_string(),
            year: "2024".to_string(),
            csl_json: json!({
                "id": key,
                "type": "article-journal",
                "title": format!("Study {key}"),
                "DOI": doi,
                "author": [{ "family": family, "given": "A" }],
                "issued": { "date-parts": [[2024]] }
            }),
        };
        let e1 = mk("K1", "Smith", "10.1038/s41558-024-0010-1");
        let e1_dup = mk(
            "K1_DUP",
            "Smith",
            "https://doi.org/10.1038/S41558-024-0010-1",
        );
        let e2 = mk("K2", "Hu", "10.1038/s41558-024-0020-2");
        let e3 = mk("K3", "Lee", "10.1038/s41558-024-0030-3");

        let f1 = wordx_cite::ZoteroLiveBuilder::build_field_xml("cm1", &[e1], "1", true).unwrap();
        let f2 =
            wordx_cite::ZoteroLiveBuilder::build_field_xml("cm2", &[e2, e3], "2\u{2013}3", true)
                .unwrap();
        let f3 =
            wordx_cite::ZoteroLiveBuilder::build_field_xml("cm3", &[e1_dup], "4", true).unwrap();

        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            &format!(
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
                    r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
                    r#"mc:Ignorable="w14" "#,
                    r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
                    r#"<w:body>"#,
                    r#"<w:p w14:paraId="00000001"><w:r><w:t>Test</w:t></w:r>{f1}<w:r><w:t xml:space="preserve">, </w:t></w:r>{f2}<w:r><w:t>.</w:t></w:r></w:p>"#,
                    r#"<w:p w14:paraId="00000002"><w:r><w:t>Dup</w:t></w:r>{f3}<w:r><w:t>.</w:t></w:r></w:p>"#,
                    r#"<w:sectPr/></w:body></w:document>"#,
                ),
                f1 = f1,
                f2 = f2,
                f3 = f3,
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
        let sha0 = sha256_file_hex(&doc_path).unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let opts = McpOptions::default();
        let cfg = WordxConfig::default();
        let doc_s = doc_path.display().to_string();
        let bad_sha = "0".repeat(64);

        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_audit",
                    "arguments": { "file": &doc_s }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_edit",
                    "arguments": { "file": &doc_s }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_edit",
                    "arguments": { "file": &doc_s, "merge_adjacent": true, "if_match": bad_sha }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_edit",
                    "arguments": { "file": &doc_s, "merge_adjacent": true, "style_mode": "nature", "if_match": &sha0 }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &doc_s } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 6);
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);

        let audit_val: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(
            audit_val["duplicate_bibliography_works"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        assert_eq!(resps[2]["result"]["isError"], true);
        assert_eq!(resps[3]["result"]["isError"], true);
        assert_eq!(
            resps[3]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );
        assert_eq!(resps[4]["result"]["isError"], false, "{}", resps[4]);
        let mg: Value =
            serde_json::from_str(resps[4]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(mg["report"]["groups_merged"], 1);
        assert_eq!(mg["report"]["groups"][0]["display_text"], "1\u{2013}3");

        let val: Value =
            serde_json::from_str(resps[5]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true, "{}", val);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_lint_acronym_plural_and_duplicate_symbol_fenced_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_acr_sym");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("nomenclature.docx");
        apply_new(
            &path,
            "nature",
            "a4",
            Some("Nomenclature"),
            Some("Author"),
            false,
        )
        .unwrap();
        {
            let mut pkg = DocxPackage::open(&path).unwrap();
            pkg.set_part_string(
                "word/document.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                    r#"<w:p><w:r><w:t>Effective forcing (EF) alters damping ratio (</w:t></w:r><m:oMath><m:r><m:t>ψ</m:t></m:r></m:oMath><w:r><w:t>) across model(s).</w:t></w:r></w:p>"#,
                    r#"<w:p><w:r><w:t>Changes in effective forcing shift damping ratio (</w:t></w:r><m:oMath><m:r><m:t>ψ</m:t></m:r></m:oMath><w:r><w:t>).</w:t></w:r></w:p>"#,
                    r#"<w:sectPr/></w:body></w:document>"#,
                ),
            );
            commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();
        }

        let p = path.display().to_string();
        let sandbox = McpSandbox::new(&[dir.clone()], true).unwrap();
        let opts = McpOptions {
            toolsets: Vec::new(),
            untrusted_fence: true,
            ..McpOptions::default()
        };
        let cfg = WordxConfig::default();
        let reqs = format!(
            "{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "wordx_lint", "arguments": { "file": &p, "profile": "nature" } } }),
        );
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 2);
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);

        assert_eq!(resps[1]["result"]["isError"], false, "{}", resps[1]);
        let raw = resps[1]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(raw.starts_with("<untrusted_docx_content>\n"));
        let inner = raw
            .strip_prefix("<untrusted_docx_content>\n")
            .unwrap()
            .strip_suffix("\n</untrusted_docx_content>")
            .unwrap();
        let lint: Value = serde_json::from_str(inner).unwrap();
        let items = lint["items"].as_array().unwrap();
        assert!(items.iter().any(|i| i["code"] == "ACR001"), "{items:?}");
        assert!(items.iter().any(|i| i["code"] == "ACR002"), "{items:?}");
        assert!(items.iter().any(|i| i["code"] == "SYM001"), "{items:?}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_merge_feedback_three_way_comments_only_and_if_match() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_merge_feedback");
        let dir = _dir_guard.path().to_path_buf();

        let base_p = dir.join("base.docx");
        let into_p = dir.join("into.docx");
        let from_p = dir.join("from.docx");
        let out_p = dir.join("merged.docx");
        let out_comments_p = dir.join("merged_comments_only.docx");

        apply_new(
            &base_p,
            "nature",
            "a4",
            Some("Paper"),
            Some("Author"),
            false,
        )
        .unwrap();
        let mut pkg_b = DocxPackage::open(&base_p).unwrap();
        pkg_b.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
                r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
                r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14">"#,
                r#"<w:body>"#,
                r#"<w:p w14:paraId="00000001"><w:r><w:t>Baseline paragraph zero.</w:t></w:r></w:p>"#,
                r#"<w:p w14:paraId="00000002"><w:r><w:t>Baseline paragraph one.</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#
            ),
        );
        commit_package(
            &mut pkg_b,
            &base_p,
            &base_p,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        // Co-author A edits p0 only.
        fs::copy(&base_p, &into_p).unwrap();
        let mut pkg_a = DocxPackage::open(&into_p).unwrap();
        pkg_a.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
                r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
                r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14">"#,
                r#"<w:body>"#,
                r#"<w:p w14:paraId="00000001"><w:r><w:t xml:space="preserve">AuthorA </w:t></w:r><w:r><w:t>paragraph zero.</w:t></w:r></w:p>"#,
                r#"<w:p w14:paraId="00000002"><w:r><w:t>Baseline paragraph one.</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#
            ),
        );
        commit_package(
            &mut pkg_a,
            &into_p,
            &into_p,
            false,
            CommitOptions::default(),
        )
        .unwrap();
        let into_sha = sha256_file_hex(&into_p).unwrap();

        // Co-author B edits p0 (conflicting) AND p1 (tracked + comment).
        fs::copy(&base_p, &from_p).unwrap();
        let mut pkg_from = DocxPackage::open(&from_p).unwrap();
        pkg_from.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
                r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
                r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14">"#,
                r#"<w:body>"#,
                r#"<w:p w14:paraId="00000001"><w:ins w:id="1" w:author="AuthorB" w:date="2026-12-01T00:00:00Z"><w:r><w:t>AuthorB </w:t></w:r></w:ins><w:r><w:t>paragraph zero.</w:t></w:r></w:p>"#,
                r#"<w:p w14:paraId="00000002"><w:commentRangeStart w:id="1"/><w:ins w:id="2" w:author="AuthorB" w:date="2026-12-01T00:00:00Z"><w:r><w:t>Revised </w:t></w:r></w:ins><w:r><w:t>paragraph one.</w:t></w:r><w:commentRangeEnd w:id="1"/><w:r><w:commentReference w:id="1"/></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#
            ),
        );
        pkg_from.set_part_string(
            "word/comments.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14">"#,
                r#"<w:comment w:id="1" w:author="AuthorB" w:date="2026-12-01T01:00:00Z" w:initials="AB"><w:p w14:paraId="44444444"><w:r><w:t>Check units.</w:t></w:r></w:p></w:comment>"#,
                r#"</w:comments>"#
            ),
        );
        commit_package(
            &mut pkg_from,
            &from_p,
            &from_p,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let opts = McpOptions::default();
        let cfg = WordxConfig::default();
        let base_s = base_p.display().to_string();
        let into_s = into_p.display().to_string();
        let from_s = from_p.display().to_string();
        let out_s = out_p.display().to_string();
        let out_c_s = out_comments_p.display().to_string();
        let bad_sha = "0".repeat(64);

        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_merge",
                    "arguments": {
                        "action": "merge_feedback",
                        "base": &base_s,
                        "into": &into_s,
                        "from": &from_s,
                        "output": &out_s,
                        "if_match": &bad_sha
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_merge",
                    "arguments": {
                        "action": "merge_feedback",
                        "base": &base_s,
                        "into": &into_s,
                        "from": &from_s,
                        "output": &out_s,
                        "if_match": &into_sha
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &out_s } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {
                    "name": "wordx_merge",
                    "arguments": {
                        "action": "merge_feedback",
                        "base": &base_s,
                        "into": &into_s,
                        "from": &from_s,
                        "output": &out_c_s,
                        "comments_only": true
                    }
                }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 5);
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);
        assert_eq!(resps[1]["result"]["isError"], true);
        assert_eq!(
            resps[1]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );

        assert_eq!(resps[2]["result"]["isError"], false, "{}", resps[2]);
        let r3: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r3["merged_paragraphs"], 1);
        assert_eq!(r3["conflicts"].as_array().unwrap().len(), 1);
        assert_eq!(r3["conflicts"][0]["para_idx"], 0);
        assert_eq!(r3["comments_imported"], 1);

        let val: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true, "{}", val);

        let r5: Value =
            serde_json::from_str(resps[4]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r5["merged_paragraphs"], 0);
        assert_eq!(r5["comments_imported"], 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_cross_doc_renumber_and_sync_frontmatter_parity() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_cross_doc_fm");
        let dir = _dir_guard.path().to_path_buf();

        let main_path = dir.join("Main.docx");
        let ed_path = dir.join("Extended_Data.docx");
        apply_new(
            &main_path,
            "nature",
            "a4",
            Some("Main"),
            Some("Author"),
            false,
        )
        .unwrap();
        apply_new(&ed_path, "nature", "a4", Some("ED"), Some("Author"), false).unwrap();

        let mut main_pkg = DocxPackage::open(&main_path).unwrap();
        main_pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>New Shared Title</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Alice Doe</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1,*</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:t>Institute of Climate</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>*Correspondence: alice@climate.org</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Abstract</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Main body cites Fig. 3, Fig. 4, and Fig. 1.</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(
            &mut main_pkg,
            &main_path,
            &main_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        let mut ed_pkg = DocxPackage::open(&ed_path).unwrap();
        ed_pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
                r#"<w:p w14:paraId="00000001"><w:pPr><w:pStyle w:val="EdTitle"/></w:pPr><w:r><w:t>Stale ED Title</w:t></w:r></w:p>"#,
                r#"<w:p w14:paraId="00000002"><w:r><w:t>Extended Data Fig. 1 | Shows Main Fig. 3 and Figs. 1–2.</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(
            &mut ed_pkg,
            &ed_path,
            &ed_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();
        let ed_sha0 = sha256_file_hex(&ed_path).unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let opts = McpOptions::default();
        let cfg = WordxConfig::default();
        let main_s = main_path.display().to_string();
        let ed_s = ed_path.display().to_string();
        let bad_sha = "0".repeat(64);

        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_figure_edit",
                    "arguments": {
                        "action": "renumber",
                        "file": &main_s,
                        "map": "3->1,4->2,1->3",
                        "cross_docs": [&ed_s]
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_eq_xref",
                    "arguments": {
                        "action": "sync_frontmatter",
                        "source": &main_s,
                        "targets": [&ed_s],
                        "check_only": true
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {
                    "name": "wordx_eq_xref",
                    "arguments": {
                        "action": "sync_frontmatter",
                        "source": &main_s,
                        "targets": [&ed_s],
                        "if_match": bad_sha
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {
                    "name": "wordx_eq_xref",
                    "arguments": {
                        "action": "sync_frontmatter",
                        "source": &main_s,
                        "targets": [&ed_s]
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &ed_s } }
            }),
        );

        let _ = ed_sha0;
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 6);
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);

        assert_eq!(resps[1]["result"]["isError"], false, "{}", resps[1]);
        let fig_res: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(fig_res["cross_docs"].as_array().unwrap().len(), 1);
        assert!(
            fig_res["cross_docs"][0]["report"]["replacements"]
                .as_u64()
                .unwrap()
                >= 2
        );

        let fm_chk: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(fm_chk["all_in_sync"], false);
        assert_eq!(resps[3]["result"]["isError"], true);
        assert_eq!(
            resps[3]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );

        assert_eq!(resps[4]["result"]["isError"], false, "{}", resps[4]);
        let fm_sync: Value =
            serde_json::from_str(resps[4]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(fm_sync["targets"][0]["report"]["updated_count"], 1);
        assert_eq!(fm_sync["targets"][0]["report"]["inserted_count"], 3);

        let val: Value =
            serde_json::from_str(resps[5]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true, "{}", val);

        let ed_pkg_after = DocxPackage::open(&ed_path).unwrap();
        let ed_xml_after = ed_pkg_after.read_part_string("word/document.xml").unwrap();
        assert!(ed_xml_after.contains("New Shared Title"));
        assert!(ed_xml_after.contains("Main Fig. 1"));
        assert!(ed_xml_after.contains("Figs. 2–3") || ed_xml_after.contains("Figs. 2\u{2013}3"));
        assert!(ed_xml_after.contains("Extended Data Fig. 1"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_format_line_number_style_and_review_export_clean() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_issue152");
        let dir = _dir_guard.path().to_path_buf();

        let tracked = dir.join("tracked.docx");
        let clean = dir.join("clean.docx");
        apply_new(
            &tracked,
            "nature",
            "a4",
            Some("Paper"),
            Some("Author"),
            false,
        )
        .unwrap();

        let mut pkg = DocxPackage::open(&tracked).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
                r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
                r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" "#,
                r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
                r#"mc:Ignorable="w14"><w:body>"#,
                r#"<w:p w14:paraId="00000001">"#,
                r#"<w:commentRangeStart w:id="0"/>"#,
                r#"<w:ins w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>Hello</w:t></w:r></w:ins>"#,
                r#"<w:del w:id="2" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>Old</w:delText></w:r></w:del>"#,
                r#"<w:r><w:rPr><w:vanish/></w:rPr><w:t>Hidden</w:t></w:r>"#,
                r#"<w:r><w:rPr><w:color w:val="C00000"/></w:rPr><w:t>Markup</w:t></w:r>"#,
                r#"<w:r><w:rPr><w:color w:val="0000FF"/><w:rStyle w:val="Hyperlink"/></w:rPr><w:t>https://doi.org/10.1038/x</w:t></w:r>"#,
                r#"<m:oMath><m:r><m:t>y</m:t></m:r></m:oMath>"#,
                r#"<w:commentRangeEnd w:id="0"/><w:r><w:commentReference w:id="0"/></w:r>"#,
                r#"</w:p><w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.set_part_string(
            "word/comments.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:comment w:id="0" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:p><w:r><w:t>Note</w:t></w:r></w:p></w:comment>"#,
                r#"</w:comments>"#,
            ),
        );
        commit_package(
            &mut pkg,
            &tracked,
            &tracked,
            false,
            CommitOptions::default(),
        )
        .unwrap();
        let sha0 = sha256_file_hex(&tracked).unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let opts = McpOptions::default();
        let cfg = WordxConfig::default();
        let tracked_s = tracked.display().to_string();
        let clean_s = clean.display().to_string();
        let bad_sha = "0".repeat(64);

        let req_fmt = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "wordx_format_apply",
                "arguments": {
                    "file": &tracked_s,
                    "target": "page",
                    "line_numbers": "continuous",
                    "line_number_font": "Arial",
                    "line_number_size": "9pt",
                    "line_number_color": "555555",
                    "if_match": &sha0
                }
            }
        });
        let mut out1 = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(format!("{req_fmt}\n").as_bytes()),
            &mut out1,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resp1: Value = serde_json::from_str(String::from_utf8(out1).unwrap().trim()).unwrap();
        assert_eq!(resp1["result"]["isError"], false, "{resp1}");
        let pkg_after_fmt = DocxPackage::open(&tracked).unwrap();
        let styles_xml = pkg_after_fmt.read_part_string("word/styles.xml").unwrap();
        assert!(styles_xml.contains(r#"w:styleId="LineNumber""#));
        assert!(styles_xml.contains(r#"w:ascii="Arial""#));
        assert!(styles_xml.contains(r#"w:sz w:val="18""#));
        assert!(styles_xml.contains(r#"w:color w:val="555555""#));

        let sha1 = sha256_file_hex(&tracked).unwrap();
        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 10, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0", "id": 11, "method": "tools/call",
                "params": {
                    "name": "wordx_review_accept",
                    "arguments": { "file": &tracked_s, "output": &tracked_s, "action": "export_clean" }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 12, "method": "tools/call",
                "params": {
                    "name": "wordx_review_accept",
                    "arguments": {
                        "file": &tracked_s, "output": &clean_s,
                        "action": "export_clean", "if_match": bad_sha
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 13, "method": "tools/call",
                "params": {
                    "name": "wordx_review_accept",
                    "arguments": {
                        "file": &tracked_s, "output": &clean_s,
                        "action": "export_clean", "normalize_review_colors": true,
                        "if_match": &sha1
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 14, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &clean_s } }
            }),
        );
        let mut out2 = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out2,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out2)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);
        assert_eq!(resps[1]["result"]["isError"], true);
        assert_eq!(resps[2]["result"]["isError"], true);
        assert_eq!(
            resps[2]["result"]["structuredContent"]["code"],
            "CONFLICT_SHA256"
        );
        assert_eq!(resps[3]["result"]["isError"], false, "{}", resps[3]);
        assert_eq!(sha256_file_hex(&tracked).unwrap(), sha1);

        let clean_rep: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(clean_rep["action"], "export_clean");
        assert_eq!(clean_rep["report"]["hidden_runs_stripped"], 1);
        assert_eq!(clean_rep["report"]["review_color_runs_cleaned"], 1);
        assert_eq!(clean_rep["report"]["remaining_review_color_runs"], 0);

        let val: Value =
            serde_json::from_str(resps[4]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(val["ok"], true, "{val}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_word_sync_schemas_and_commit_opts_plumbing() {
        let defs = tool_definitions();
        assert_eq!(defs.len(), 50);

        let mut mutating_count = 0usize;
        for def in defs {
            let name = def["name"].as_str().unwrap();
            let props = def["inputSchema"]["properties"].as_object().unwrap();
            let is_mutating_schema = props.contains_key("dry_run")
                || (props.contains_key("output")
                    && !matches!(name, "wordx_export" | "wordx_cite_list"));
            if is_mutating_schema {
                mutating_count += 1;
                assert!(
                    props.contains_key("word_sync"),
                    "mutating MCP schema '{name}' missing 'word_sync' property"
                );
                assert_eq!(props["word_sync"]["type"], "boolean");
            }
        }
        assert!(mutating_count >= 30);

        let cfg = WordxConfig::default();
        assert!(!mcp_commit_opts(&json!({}), &cfg, false).word_sync);
        assert!(!mcp_commit_opts(&json!({ "word_sync": false }), &cfg, false).word_sync);
        assert!(mcp_commit_opts(&json!({ "word_sync": true }), &cfg, false).word_sync);

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_word_sync");
        let dir = _dir_guard.path().to_path_buf();
        let doc = dir.join("doc.docx");
        apply_new(&doc, "nature", "a4", Some("Title"), Some("Author"), false).unwrap();

        let p = doc.display().to_string();
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let opts = McpOptions::default();
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "wordx_meta",
                "arguments": {
                    "file": &p,
                    "action": "set",
                    "title": "Updated via word_sync",
                    "word_sync": true,
                    "dry_run": true
                }
            }
        });
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(format!("{req}\n").as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resp: Value = serde_json::from_str(String::from_utf8(out).unwrap().trim()).unwrap();
        assert_eq!(resp["result"]["isError"], false, "{resp}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_table_tracked_delete_row_and_convert_to_text() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_tbl_c6");
        let dir = _dir_guard.path().to_path_buf();
        let doc = dir.join("doc.docx");
        apply_new(
            &doc,
            "nature",
            "a4",
            Some("Table Test"),
            Some("Author"),
            false,
        )
        .unwrap();

        let csv_payload = "ColA,ColB\nAlpha,10\nBeta,20\n";
        let mut pkg = DocxPackage::open(&doc).unwrap();
        apply_table_from_csv(&mut pkg, csv_payload, Some("p0"), Some("apa"), true, ',').unwrap();
        pkg.save_atomic(
            &doc,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let p = doc.display().to_string();
        let tracked_out = dir.join("tracked.docx").display().to_string();
        let converted_out = dir.join("converted.docx").display().to_string();
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let opts = McpOptions::default();
        let cfg = WordxConfig::default();

        let reqs = format!(
            "{}\n{}\n",
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "wordx_table_edit",
                    "arguments": {
                        "file": &p,
                        "output": &tracked_out,
                        "action": "delete_row",
                        "table": 0,
                        "row": 1,
                        "track": true,
                        "author": "Reviewer A"
                    }
                }
            }))
            .unwrap(),
            serde_json::to_string(&json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_table_edit",
                    "arguments": {
                        "file": &p,
                        "output": &converted_out,
                        "action": "convert_to_text",
                        "table": 0
                    }
                }
            }))
            .unwrap(),
        );
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 2);
        assert_eq!(resps[0]["result"]["isError"], false, "{}", resps[0]);
        let r0: Value =
            serde_json::from_str(resps[0]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r0["report"]["track_changes"], true);
        let tracked_xml = DocxPackage::open(&tracked_out)
            .unwrap()
            .read_part_string("word/document.xml")
            .unwrap();
        assert!(tracked_xml.contains("<w:trPr>") && tracked_xml.contains("<w:del "));
        assert!(tracked_xml.contains("Reviewer A"));

        assert_eq!(resps[1]["result"]["isError"], false, "{}", resps[1]);
        let r1: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r1["report"]["action"], "table_convert_to_text");
        assert!(r1["report"]["paragraphs_extracted"].as_u64().unwrap() >= 4);
        let converted_xml = DocxPackage::open(&converted_out)
            .unwrap()
            .read_part_string("word/document.xml")
            .unwrap();
        assert!(!converted_xml.contains("<w:tbl"));
        assert!(converted_xml.contains("Alpha") && converted_xml.contains("Beta"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_sanitize_and_xref_sync_readonly_guard_and_cache_invalidation() {
        assert_eq!(tool_definitions().len(), 50);

        assert!(!tool_is_mutating(
            "wordx_sanitize",
            &json!({ "inspect_only": true })
        ));
        assert!(tool_is_mutating(
            "wordx_sanitize",
            &json!({ "inspect_only": false })
        ));
        assert!(tool_is_mutating(
            "wordx_sanitize",
            &json!({ "strip_rsids": true })
        ));
        assert!(!tool_is_mutating(
            "wordx_xref_sync",
            &json!({ "action": "list" })
        ));
        assert!(tool_is_mutating(
            "wordx_xref_sync",
            &json!({ "action": "sync" })
        ));
        assert!(tool_is_mutating("wordx_xref_sync", &json!({})));
        assert!(!tool_is_mutating(
            "wordx_export",
            &json!({ "action": "md" })
        ));
        assert!(tool_is_mutating(
            "wordx_export",
            &json!({ "action": "md", "output": "out.md" })
        ));

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_ro_guard");
        let dir = _dir_guard.path().to_path_buf();
        let doc = dir.join("guard.docx");
        apply_new(&doc, "blank", "a4", Some("Draft"), Some("Tester"), false).unwrap();
        {
            let mut pkg = DocxPackage::open(&doc).unwrap();
            pkg.set_part_string(
                "word/document.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                    r#"<w:p><w:r><w:t>Visible text. </w:t></w:r><w:r><w:rPr><w:vanish/></w:rPr><w:t>Hidden note</w:t></w:r></w:p>"#,
                    r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
                ),
            );
            commit_package(&mut pkg, &doc, &doc, false, CommitOptions::default()).unwrap();
        }

        let p = doc.display().to_string();
        let missing = dir.join("missing.docx").display().to_string();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();

        // Read-only mode allows inspect_only=true and xref list, rejects mutating tools up-front.
        let ro_sandbox = McpSandbox::new(&[dir.clone()], true).unwrap();
        let ro_reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_sanitize", "arguments": { "file": &p, "inspect_only": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_sanitize", "arguments": { "file": &missing, "strip_hidden_text": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_xref_sync", "arguments": { "file": &p, "action": "list" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_xref_sync", "arguments": { "file": &p, "action": "sync" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_new", "arguments": { "file": &missing } }
            }),
        );
        let mut ro_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(ro_reqs.as_bytes()),
            &mut ro_out,
            &ro_sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let ro_resps: Vec<Value> = String::from_utf8(ro_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(ro_resps.len(), 5);
        assert_eq!(ro_resps[0]["result"]["isError"], false, "{}", ro_resps[0]);
        for idx in [1usize, 3usize, 4usize] {
            assert_eq!(
                ro_resps[idx]["result"]["isError"], true,
                "{}",
                ro_resps[idx]
            );
            assert_eq!(
                ro_resps[idx]["result"]["structuredContent"]["code"], "PATH_DENIED",
                "{}",
                ro_resps[idx]
            );
            assert!(
                ro_resps[idx]["result"]["structuredContent"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("--read-only"),
                "{}",
                ro_resps[idx]
            );
        }
        assert_eq!(ro_resps[2]["result"]["isError"], false, "{}", ro_resps[2]);

        // Mutating wordx_sanitize invalidates doc_cache in read-write mode.
        let rw_sandbox = McpSandbox::new(&[dir.clone()], false).unwrap();
        let rw_reqs = format!(
            "{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": &p } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 11, "method": "tools/call",
                "params": { "name": "wordx_sanitize", "arguments": { "file": &p, "strip_hidden_text": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 12, "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": &p } }
            }),
        );
        let mut rw_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(rw_reqs.as_bytes()),
            &mut rw_out,
            &rw_sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let rw_resps: Vec<Value> = String::from_utf8(rw_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rw_resps.len(), 3);
        assert_eq!(rw_resps[0]["result"]["isError"], false);
        assert_eq!(rw_resps[1]["result"]["isError"], false);
        assert_eq!(rw_resps[2]["result"]["isError"], false);
        assert!(
            rw_resps[0]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Hidden note")
        );
        assert!(
            !rw_resps[2]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Hidden note")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    fn encode_utf16_le_with_bom(text: &str) -> Vec<u8> {
        let mut out = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    #[test]
    fn mcp_framing_supports_out_of_order_headers_and_newline_json() {
        let body1 = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let body2 = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
        let body3 = r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#;
        let stream = format!(
            "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}\
             X-Trace: req-2\ncontent-length: {}\nContent-Type: application/json\n\n{}\
             {}\n",
            body1.len(),
            body1,
            body2.len(),
            body2,
            body3,
        );
        let mut reader = Cursor::new(stream.as_bytes());
        assert_eq!(
            read_next_mcp_message(&mut reader).unwrap().as_deref(),
            Some(body1)
        );
        assert_eq!(
            read_next_mcp_message(&mut reader).unwrap().as_deref(),
            Some(body2)
        );
        assert_eq!(
            read_next_mcp_message(&mut reader).unwrap().as_deref(),
            Some(body3)
        );
        assert_eq!(read_next_mcp_message(&mut reader).unwrap(), None);

        // Missing Content-Length in header-framed block fails cleanly.
        let missing_cl = "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n{}";
        let err = read_next_mcp_message(&mut Cursor::new(missing_cl.as_bytes())).unwrap_err();
        assert!(err.contains("Content-Length"), "got: {err}");

        // First header line > MAX_HEADER_LINE_BYTES (64 KiB) is rejected.
        let big_ct = format!(
            "Content-Type: {}\r\nContent-Length: 2\r\n\r\n{{}}",
            "a".repeat(MAX_HEADER_LINE_BYTES + 16)
        );
        let ct_err = read_next_mcp_message(&mut Cursor::new(big_ct.as_bytes())).unwrap_err();
        assert!(ct_err.contains("exceeds maximum"), "got: {ct_err}");
    }

    fn create_doc_with_para(path: &Path, title: &str, text: &str) {
        apply_new(path, "blank", "a4", Some(title), Some("Author"), false).unwrap();
        let mut pkg = DocxPackage::open(path).unwrap();
        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        let idx = DocumentIndex::parse(&doc_xml).unwrap();
        let (updated, _) = edit_insert_paragraph(
            &doc_xml,
            &idx,
            &ParaSelector::Index(0),
            false,
            text,
            &EditOptions::default(),
        )
        .unwrap();
        pkg.set_part_string("word/document.xml", &updated);
        commit_package(&mut pkg, path, path, false, CommitOptions::default()).unwrap();
    }

    #[test]
    fn mcp_wordx_diff_readonly_guard_and_output_cache_invalidation() {
        assert_eq!(tool_definitions().len(), 50);
        assert!(tool_is_mutating("wordx_diff", &json!({})));

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_diff_guard");
        let dir = _dir_guard.path().to_path_buf();

        let old_doc = dir.join("old.docx");
        let new_doc = dir.join("new.docx");
        let out_doc = dir.join("diff_out.docx");
        create_doc_with_para(&old_doc, "Old", "Original sentence");
        create_doc_with_para(&new_doc, "New", "Revised sentence");

        // Pre-seed out_doc with different text so cache invalidation can be verified.
        create_doc_with_para(&out_doc, "Out", "Stale cached marker");

        let old_s = old_doc.display().to_string();
        let new_s = new_doc.display().to_string();
        let out_s = out_doc.display().to_string();
        let cfg = WordxConfig::default();

        // Read-only mode rejects wordx_diff before dispatch.
        let ro_sandbox = McpSandbox::new(&[dir.clone()], true).unwrap();
        let ro_req = format!(
            "{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "wordx_diff",
                    "arguments": { "old_file": &old_s, "new_file": &new_s, "output": &out_s }
                }
            })
        );
        let mut ro_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(ro_req.as_bytes()),
            &mut ro_out,
            &ro_sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let ro_resp: Value =
            serde_json::from_str(String::from_utf8(ro_out).unwrap().trim()).unwrap();
        assert_eq!(ro_resp["result"]["isError"], true, "{ro_resp}");
        assert_eq!(
            ro_resp["result"]["structuredContent"]["code"], "PATH_DENIED",
            "{ro_resp}"
        );

        // Read-write mode writes diff and invalidates cached `output`.
        let rw_sandbox = McpSandbox::new(&[dir.clone()], false).unwrap();
        let rw_reqs = format!(
            "{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": &out_s } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 11, "method": "tools/call",
                "params": {
                    "name": "wordx_diff",
                    "arguments": { "old_file": &old_s, "new_file": &new_s, "output": &out_s }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 12, "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": &out_s } }
            }),
        );
        let mut rw_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(rw_reqs.as_bytes()),
            &mut rw_out,
            &rw_sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let rw_resps: Vec<Value> = String::from_utf8(rw_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rw_resps.len(), 3);
        assert_eq!(rw_resps[0]["result"]["isError"], false, "{}", rw_resps[0]);
        assert_eq!(rw_resps[1]["result"]["isError"], false, "{}", rw_resps[1]);
        assert_eq!(rw_resps[2]["result"]["isError"], false, "{}", rw_resps[2]);
        assert!(
            rw_resps[0]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Stale cached marker")
        );
        assert!(
            !rw_resps[2]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Stale cached marker")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_bom_utf16_template_data_file_and_csv_file() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_bom");
        let dir = _dir_guard.path().to_path_buf();

        let doc = dir.join("tpl.docx");
        apply_new(&doc, "blank", "a4", Some("BOM"), Some("Tester"), false).unwrap();
        let mut pkg = DocxPackage::open(&doc).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:body><w:p><w:r><w:t>Hello {{name}}</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#
            ),
        );
        commit_package(&mut pkg, &doc, &doc, false, CommitOptions::default()).unwrap();

        // UTF-16LE BOM template_data_file
        let tpl_json = dir.join("data_utf16.json");
        fs::write(
            &tpl_json,
            encode_utf16_le_with_bom(r#"{"name":"Ada Lovelace"}"#),
        )
        .unwrap();

        // UTF-8 BOM csv_file and UTF-16LE BOM csv_file
        let csv_utf8_bom = dir.join("table_utf8_bom.csv");
        let mut utf8_bytes = vec![0xEF, 0xBB, 0xBF];
        utf8_bytes.extend_from_slice(b"Metric,Score\r\nPrecision,0.98\r\n");
        fs::write(&csv_utf8_bom, utf8_bytes).unwrap();

        let csv_utf16_bom = dir.join("table_utf16.csv");
        fs::write(
            &csv_utf16_bom,
            encode_utf16_le_with_bom("Item,Value\r\nRecall,0.95\r\n"),
        )
        .unwrap();

        let doc_s = doc.display().to_string();
        let tpl_s = tpl_json.display().to_string();
        let csv8_s = csv_utf8_bom.display().to_string();
        let csv16_s = csv_utf16_bom.display().to_string();
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "wordx_edit_replace_text",
                    "arguments": {
                        "file": &doc_s,
                        "template_action": "fill",
                        "template_data_file": &tpl_s
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_table_edit",
                    "arguments": {
                        "file": &doc_s,
                        "action": "from_csv",
                        "csv_file": &csv8_s,
                        "after": "p0",
                        "has_header": true
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_table_edit",
                    "arguments": {
                        "file": &doc_s,
                        "action": "from_csv",
                        "csv_file": &csv16_s,
                        "after": "p0",
                        "has_header": true
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": &doc_s } }
            }),
        );
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);
        for r in &resps {
            assert_eq!(r["result"]["isError"], false, "{r}");
        }
        let read_txt = resps[3]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(read_txt.contains("Ada Lovelace"), "{read_txt}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_overwrite_false_and_no_overwrite_policy_guard() {
        assert_eq!(tool_definitions().len(), 50);

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_no_overwrite");
        let dir = _dir_guard.path().to_path_buf();

        let src = dir.join("src.docx");
        let existing_out = dir.join("existing.docx");
        let fresh_out = dir.join("fresh.docx");
        create_doc_with_para(&src, "Src", "Hello world");

        let sentinel = b"DO-NOT-CLOBBER-SENTINEL";
        fs::write(&existing_out, sentinel).unwrap();

        let src_s = src.display().to_string();
        let existing_s = existing_out.display().to_string();
        let fresh_s = fresh_out.display().to_string();
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();

        // 1. Per-call `overwrite: false` blocks existing `output`, allows new `output`.
        let reqs_per_call = format!(
            "{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "wordx_edit_replace_text",
                    "arguments": {
                        "file": &src_s,
                        "para": "p1",
                        "old": "world",
                        "new": "WordX",
                        "output": &existing_s,
                        "overwrite": false
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_edit_replace_text",
                    "arguments": {
                        "file": &src_s,
                        "para": "p1",
                        "old": "world",
                        "new": "WordX",
                        "output": &fresh_s,
                        "overwrite": false
                    }
                }
            }),
        );
        let mut out1 = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs_per_call.as_bytes()),
            &mut out1,
            &sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let resps1: Vec<Value> = String::from_utf8(out1)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps1.len(), 2);
        assert_eq!(resps1[0]["result"]["isError"], true, "{}", resps1[0]);
        assert_eq!(
            resps1[0]["result"]["structuredContent"]["code"], "PATH_DENIED",
            "{}",
            resps1[0]
        );
        assert_eq!(fs::read(&existing_out).unwrap(), sentinel);
        assert_eq!(resps1[1]["result"]["isError"], false, "{}", resps1[1]);
        assert!(fresh_out.exists());

        // 2. Server-level `no_overwrite: true` blocks even if caller passes `overwrite: true`.
        let no_ow_opts = McpOptions {
            no_overwrite: true,
            ..McpOptions::default()
        };
        let req_server = format!(
            "{}\n",
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_edit_replace_text",
                    "arguments": {
                        "file": &src_s,
                        "para": "p1",
                        "old": "world",
                        "new": "WordX",
                        "output": &existing_s,
                        "overwrite": true
                    }
                }
            })
        );
        let mut out2 = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(req_server.as_bytes()),
            &mut out2,
            &sandbox,
            &no_ow_opts,
            &cfg,
        )
        .unwrap();
        let resp2: Value = serde_json::from_str(String::from_utf8(out2).unwrap().trim()).unwrap();
        assert_eq!(resp2["result"]["isError"], true, "{resp2}");
        assert_eq!(
            resp2["result"]["structuredContent"]["code"], "PATH_DENIED",
            "{resp2}"
        );
        assert_eq!(fs::read(&existing_out).unwrap(), sentinel);

        // 3. In-place edit (output omitted) is also blocked under `overwrite: false` and `no_overwrite: true`,
        // while tools where `file` is read-only input (e.g. `wordx_export` to a fresh `output`) still succeed.
        let src_before = fs::read(&src).unwrap();
        let exported_md = dir.join("exported.md");
        let exported_md_s = exported_md.display().to_string();
        let req_inplace = format!(
            "{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {
                    "name": "wordx_edit_replace_text",
                    "arguments": {
                        "file": &src_s,
                        "para": "p1",
                        "old": "world",
                        "new": "Blocked",
                        "overwrite": false
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {
                    "name": "wordx_export",
                    "arguments": {
                        "file": &src_s,
                        "action": "md",
                        "output": &exported_md_s
                    }
                }
            }),
        );
        let mut out3 = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(req_inplace.as_bytes()),
            &mut out3,
            &sandbox,
            &no_ow_opts,
            &cfg,
        )
        .unwrap();
        let resps3: Vec<Value> = String::from_utf8(out3)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps3.len(), 2);
        assert_eq!(resps3[0]["result"]["isError"], true, "{}", resps3[0]);
        assert_eq!(
            resps3[0]["result"]["structuredContent"]["code"], "PATH_DENIED",
            "{}",
            resps3[0]
        );
        assert_eq!(fs::read(&src).unwrap(), src_before);
        assert_eq!(resps3[1]["result"]["isError"], false, "{}", resps3[1]);
        assert!(exported_md.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_wordx_link_update_atomic_multipart_cache_invalidation_and_readonly_guard() {
        let defs = tool_definitions();
        assert_eq!(defs.len(), 50);
        let link_def = defs.iter().find(|d| d["name"] == "wordx_link").unwrap();
        let actions = link_def["inputSchema"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap();
        assert!(actions.iter().any(|v| v == "update"));
        for prop in [
            "old_url",
            "new_url",
            "r_id",
            "update_text",
            "new_text",
            "part",
            "output",
            "if_match",
            "dry_run",
            "word_sync",
            "no_backup",
        ] {
            assert!(
                link_def["inputSchema"]["properties"].get(prop).is_some(),
                "wordx_link schema missing property '{prop}'"
            );
        }

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_link_update");
        let dir = _dir_guard.path().to_path_buf();

        let doc_path = dir.join("links.docx");
        create_doc_with_para(&doc_path, "Links", "placeholder");
        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:hyperlink r:id="rId20"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/><w:sz w:val="24"/></w:rPr><w:t>https://example.org/old-repo</w:t></w:r></w:hyperlink></w:p>"#,
                r#"<w:p><w:hyperlink r:id="rId21"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr><w:t>Custom Label</w:t></w:r></w:hyperlink></w:p>"#,
                r#"<w:sectPr><w:headerReference w:type="default" r:id="rId22"/></w:sectPr>"#,
                r#"</w:body></w:document>"#,
            ),
        );
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rId20" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/old-repo" TargetMode="External"/>"#,
                r#"<Relationship Id="rId21" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/old-custom" TargetMode="External"/>"#,
                r#"<Relationship Id="rId22" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>"#,
                r#"</Relationships>"#,
            ),
        );
        pkg.set_part_string(
            "word/header1.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
                r#"<w:p><w:hyperlink r:id="rId1"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr><w:t>https://example.org/old-header</w:t></w:r></w:hyperlink></w:p>"#,
                r#"</w:hdr>"#,
            ),
        );
        pkg.set_part_string(
            "word/_rels/header1.xml.rels",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/old-header" TargetMode="External"/>"#,
                r#"</Relationships>"#,
            ),
        );
        pkg.save_atomic(
            &doc_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let doc_s = doc_path.display().to_string();
        let cfg = WordxConfig::default();

        // 1. Read-only mode permits list/check and blocks action: "update".
        let ro_sandbox = McpSandbox::new(&[dir.clone()], true).unwrap();
        let bytes_before_ro = fs::read(&doc_path).unwrap();
        let ro_reqs = format!(
            "{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_link", "arguments": { "file": &doc_s, "action": "list" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_link", "arguments": { "file": &doc_s, "action": "check" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_link",
                    "arguments": {
                        "file": &doc_s,
                        "action": "update",
                        "old_url": "https://example.org/old-repo",
                        "new_url": "https://example.org/new-repo"
                    }
                }
            }),
        );
        let mut ro_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(ro_reqs.as_bytes()),
            &mut ro_out,
            &ro_sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let ro_resps: Vec<Value> = String::from_utf8(ro_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(ro_resps.len(), 3);
        assert_eq!(ro_resps[0]["result"]["isError"], false, "{}", ro_resps[0]);
        assert_eq!(ro_resps[1]["result"]["isError"], false, "{}", ro_resps[1]);
        assert_eq!(ro_resps[2]["result"]["isError"], true, "{}", ro_resps[2]);
        assert_eq!(fs::read(&doc_path).unwrap(), bytes_before_ro);

        // 2. Writable session: warm cache -> dry_run -> commit -> cache invalidated -> update custom + header1 -> validate.
        let rw_sandbox = McpSandbox::new(&[dir.clone()], false).unwrap();
        let rw_reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                "params": { "name": "wordx_link", "arguments": { "file": &doc_s, "action": "list" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 11, "method": "tools/call",
                "params": {
                    "name": "wordx_link",
                    "arguments": {
                        "file": &doc_s,
                        "action": "update",
                        "old_url": "https://example.org/old-repo",
                        "new_url": "https://example.org/new-repo",
                        "dry_run": true
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 12, "method": "tools/call",
                "params": {
                    "name": "wordx_link",
                    "arguments": {
                        "file": &doc_s,
                        "action": "update",
                        "old_url": "https://example.org/old-repo",
                        "new_url": "https://example.org/new-repo",
                        "no_backup": true
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 13, "method": "tools/call",
                "params": { "name": "wordx_link", "arguments": { "file": &doc_s, "action": "list" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 14, "method": "tools/call",
                "params": {
                    "name": "wordx_link",
                    "arguments": {
                        "file": &doc_s,
                        "action": "update",
                        "r_id": "rId21",
                        "new_url": "https://example.org/new-custom",
                        "update_text": true,
                        "no_backup": true
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 15, "method": "tools/call",
                "params": {
                    "name": "wordx_link",
                    "arguments": {
                        "file": &doc_s,
                        "action": "update",
                        "part": "header1",
                        "old_url": "https://example.org/old-header",
                        "new_url": "https://example.org/new-header",
                        "no_backup": true
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 16, "method": "tools/call",
                "params": {
                    "name": "wordx_link",
                    "arguments": {
                        "file": &doc_s,
                        "action": "list",
                        "part": "header1"
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 17, "method": "tools/call",
                "params": {
                    "name": "wordx_validate",
                    "arguments": { "file": &doc_s }
                }
            }),
        );
        let mut rw_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(rw_reqs.as_bytes()),
            &mut rw_out,
            &rw_sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let rw_resps: Vec<Value> = String::from_utf8(rw_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rw_resps.len(), 8);
        for (i, r) in rw_resps.iter().enumerate() {
            assert_eq!(r["result"]["isError"], false, "step {i} failed: {r}");
        }

        // Dry run reported 1 rel & 1 text update with dry_run=true.
        let dry_payload: Value = serde_json::from_str(
            rw_resps[1]["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(dry_payload["dry_run"], true);
        assert_eq!(dry_payload["rels_updated"], 1);
        assert_eq!(dry_payload["text_updated"], 1);

        // In-place commit with no_backup created zero backup_session file.
        assert!(!dir.join("links.backup_session.docx").exists());

        // Cache invalidation: list immediately after update sees new URL & auto-updated display text.
        let list_after: Value = serde_json::from_str(
            rw_resps[3]["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(list_after[0]["url"], "https://example.org/new-repo");
        assert_eq!(list_after[0]["text"], "https://example.org/new-repo");
        assert_eq!(list_after[1]["url"], "https://example.org/old-custom");
        assert_eq!(list_after[1]["text"], "Custom Label");

        // Header1 update verified via part-scoped list.
        let hdr_list: Value = serde_json::from_str(
            rw_resps[6]["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(hdr_list[0]["url"], "https://example.org/new-header");
        assert_eq!(hdr_list[0]["text"], "https://example.org/new-header");

        // Full package validation passes cleanly.
        let val_payload: Value = serde_json::from_str(
            rw_resps[7]["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(val_payload["ok"], true, "{val_payload}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_inspect_validate_single_open_parse_and_batch_targeted_invalidation() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_236_cache");
        let dir = _dir_guard.path();
        let doc_a = dir.join("doc_a.docx");
        let doc_b = dir.join("doc_b.docx");
        apply_new(
            &doc_a,
            "blank",
            "a4",
            Some("Alpha body"),
            Some("Tester"),
            false,
        )
        .unwrap();
        apply_new(
            &doc_b,
            "blank",
            "a4",
            Some("Beta body"),
            Some("Tester"),
            false,
        )
        .unwrap();

        let a_s = doc_a.display().to_string();
        let b_s = doc_b.display().to_string();
        let sandbox = McpSandbox::new(&[dir.to_path_buf()], false).unwrap();
        let cfg = WordxConfig::default();

        // 1. Cold wordx_inspect + warm wordx_validate on doc_a must perform exactly 1 ZIP open & 1 DocumentIndex parse total.
        crate::commands::reset_counted_io();
        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "wordx_inspect", "arguments": { "file": &a_s } } }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "wordx_validate", "arguments": { "file": &a_s } } }),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "wordx_read", "arguments": { "file": &b_s } } }),
            json!({ "jsonrpc": "2.0", "id": 4, "method": "wordx/cache_stats" }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {
                    "name": "wordx_batch",
                    "arguments": {
                        "file": &a_s,
                        "ops": [{ "op": "replace_text", "para": "p0", "old": "Alpha", "new": "Gamma" }]
                    }
                }
            }),
            json!({ "jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": { "name": "wordx_read", "arguments": { "file": &b_s } } }),
            json!({ "jsonrpc": "2.0", "id": 7, "method": "wordx/cache_stats" }),
        );
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let (opens, indexes) = crate::commands::counted_io_counts();
        assert_eq!(
            opens, 2,
            "expected 1 open for doc_a + 1 open for doc_b (no double-open)"
        );
        assert_eq!(
            indexes, 2,
            "expected 1 DocumentIndex parse for doc_a + 1 for doc_b (no double-parse)"
        );

        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 7);
        assert_eq!(resps[0]["result"]["isError"], false);
        assert_eq!(resps[1]["result"]["isError"], false);
        assert_eq!(resps[2]["result"]["isError"], false);

        let inspect_json: Value =
            serde_json::from_str(resps[0]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let validate_json: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(inspect_json["paragraphs"], 1);
        assert_eq!(validate_json["ok"], true);

        // Before batch: 2 misses (doc_a, doc_b), 1 hit (doc_a validate), 2 entries.
        assert_eq!(resps[3]["result"]["misses"], 2);
        assert_eq!(resps[3]["result"]["hits"], 1);
        assert_eq!(resps[3]["result"]["entries"], 2);

        // After batch on doc_a + wordx_read on doc_b: doc_b stayed cached (hit!), doc_a was evicted (entries == 1, misses stayed 2, hits became 2).
        assert_eq!(resps[4]["result"]["isError"], false);
        assert_eq!(resps[5]["result"]["isError"], false);
        assert_eq!(resps[6]["result"]["misses"], 2);
        assert_eq!(resps[6]["result"]["hits"], 2);
        assert_eq!(resps[6]["result"]["entries"], 1);

        // Also test cold wordx_validate first -> warm wordx_inspect uses single open/parse.
        crate::commands::reset_counted_io();
        let reqs2 = format!(
            "{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": { "name": "wordx_validate", "arguments": { "file": &a_s } } }),
            json!({ "jsonrpc": "2.0", "id": 11, "method": "tools/call", "params": { "name": "wordx_inspect", "arguments": { "file": &a_s } } }),
        );
        let mut out2 = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs2.as_bytes()),
            &mut out2,
            &sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let (opens2, indexes2) = crate::commands::counted_io_counts();
        assert_eq!(
            opens2, 1,
            "cold wordx_validate + warm wordx_inspect must open once"
        );
        assert_eq!(
            indexes2, 1,
            "cold wordx_validate + warm wordx_inspect must parse DocumentIndex once"
        );
    }

    #[test]
    fn mcp_search_part_all_scans_all_story_parts_and_tags_part() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_search_all");
        let dir = _dir_guard.path();
        let doc_path = dir.join("multi.docx");
        apply_new(
            &doc_path,
            "blank",
            "a4",
            Some("Search"),
            Some("Author"),
            false,
        )
        .unwrap();

        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:r><w:t>Token alpha in body</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.set_part_string(
            "word/header2.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:p><w:r><w:t>Token beta in header2</w:t></w:r></w:p>"#,
                r#"</w:hdr>"#,
            ),
        );
        pkg.set_part_string(
            "word/footer1.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:p><w:r><w:t>Token gamma in footer1</w:t></w:r></w:p>"#,
                r#"</w:ftr>"#,
            ),
        );
        pkg.set_part_string(
            "word/footnotes.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:footnote w:id="1"><w:p><w:r><w:t>Token delta in footnote</w:t></w:r></w:p></w:footnote>"#,
                r#"</w:footnotes>"#,
            ),
        );
        pkg.set_part_string(
            "word/endnotes.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:endnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:endnote w:id="1"><w:p><w:r><w:t>Token epsilon in endnote</w:t></w:r></w:p></w:endnote>"#,
                r#"</w:endnotes>"#,
            ),
        );
        pkg.set_part_string(
            "word/comments.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:comment w:id="0" w:author="Rev" w:date="2026-01-01T00:00:00Z"><w:p><w:r><w:t>Token zeta in comment</w:t></w:r></w:p></w:comment>"#,
                r#"</w:comments>"#,
            ),
        );
        pkg.save_atomic(
            &doc_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let doc_s = doc_path.display().to_string();
        let sandbox = McpSandbox::new(&[dir.to_path_buf()], true).unwrap();
        let cfg = WordxConfig::default();

        // Call cold wordx_search(part="all"), warm cache via wordx_read, then call warm wordx_search(part="all").
        let reqs = format!(
            "{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_search", "arguments": { "file": &doc_s, "pattern": "Token", "part": "all" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": &doc_s } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_search", "arguments": { "file": &doc_s, "pattern": "Token", "part": "all" } }
            }),
        );
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 3);
        let cold: Value =
            serde_json::from_str(resps[0]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let warm: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(cold["total"], 6);
        assert_eq!(cold["items"], warm["items"]);
        let parts: Vec<&str> = cold["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["part"].as_str().unwrap())
            .collect();
        assert_eq!(
            parts,
            vec![
                "word/document.xml",
                "word/header2.xml",
                "word/footer1.xml",
                "word/footnotes.xml",
                "word/endnotes.xml",
                "word/comments.xml",
            ]
        );
    }

    #[test]
    fn mcp_toc_toc_styles_clean_outline_and_sanitize_clear_update_fields_preserve_50_tools() {
        assert_eq!(tool_definitions().len(), 50);
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_wave2_toc");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("toc.docx");

        apply_new(&path, "blank", "a4", Some("Wave2"), Some("Tester"), false).unwrap();
        {
            let mut pkg = DocxPackage::open(&path).unwrap();
            pkg.set_part_string(
                "word/document.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                    r#"<w:p><w:r><w:t>Front</w:t></w:r></w:p>"#,
                    r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Methods</w:t></w:r></w:p>"#,
                    r#"<w:p><w:pPr><w:outlineLvl w:val="2"/></w:pPr><w:r><w:t>Body with stray outline</w:t></w:r></w:p>"#,
                    r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr></w:body></w:document>"#,
                ),
            );
            pkg.set_part_string(
                "word/settings.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                    r#"<w:updateFields w:val="true"/>"#,
                    r#"</w:settings>"#,
                ),
            );
            commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();
        }

        let p = path.display().to_string();
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p, "target": "clean_outline" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_format_apply",
                    "arguments": {
                        "file": &p,
                        "target": "toc",
                        "kind": "toc",
                        "after": "p0",
                        "title": "Contents",
                        "levels": "1-3",
                        "populate": true,
                        "wrap_sdt": true,
                        "harden_styles": true
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {
                    "name": "wordx_format_apply",
                    "arguments": {
                        "file": &p,
                        "target": "toc_styles",
                        "latin_font": "Times New Roman",
                        "cjk_font": "SimSun"
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {
                    "name": "wordx_sanitize",
                    "arguments": { "file": &p, "clear_update_fields": true }
                }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 5);
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);

        let clean_val: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(clean_val["report"]["cleaned_count"], 1);

        let toc_val: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(toc_val["report"]["populated"], true);
        assert_eq!(toc_val["report"]["wrap_sdt"], true);
        assert_eq!(toc_val["report"]["update_fields_enabled"], false);

        let ts_val: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(ts_val["styles_updated"], 0);

        let san_val: Value =
            serde_json::from_str(resps[4]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(san_val["report"]["update_fields_cleared"], true);

        let after_pkg = DocxPackage::open(&path).unwrap();
        let doc_xml = after_pkg.read_part_string("word/document.xml").unwrap();
        assert!(doc_xml.contains("<w:sdt>"));
        assert!(doc_xml.contains("Methods"));
        assert!(
            !after_pkg
                .read_part_string("word/settings.xml")
                .unwrap()
                .contains("updateFields")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_wave3_citation_and_bib_style_suite_preserves_50_tools() {
        assert_eq!(tool_definitions().len(), 50);
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_wave3_cite");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("manuscript.docx");
        let bib_path = dir.join("refs.bib");
        let db_path = dir.join("zotero.sqlite");

        fs::write(
            &bib_path,
            concat!(
                "@article{wang2024,\n",
                "  author = {王明},\n",
                "  title = {中文文档排版与索引方法},\n",
                "  journal = {软件学报},\n",
                "  year = {2024},\n",
                "  language = {中文}\n",
                "}\n"
            ),
        )
        .unwrap();

        let sql = concat!(
            "CREATE TABLE settings (setting TEXT, key TEXT, value TEXT);",
            "INSERT INTO settings VALUES ('account', 'userID', '12345678');",
            "CREATE TABLE libraries (libraryID INTEGER PRIMARY KEY, type TEXT NOT NULL, editable INTEGER, filesEditable INTEGER, archived INTEGER);",
            "INSERT INTO libraries VALUES (1, 'user', 1, 1, 0), (2, 'group', 1, 1, 0);",
            "CREATE TABLE groups (groupID INTEGER PRIMARY KEY, libraryID INTEGER NOT NULL, name TEXT NOT NULL, description TEXT);",
            "INSERT INTO groups VALUES (987654, 2, 'Shared Lab', '');",
            "CREATE TABLE itemTypes (itemTypeID INTEGER PRIMARY KEY, typeName TEXT);",
            "INSERT INTO itemTypes VALUES (1, 'journalArticle');",
            "CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY);",
            "CREATE TABLE items (itemID INTEGER PRIMARY KEY, itemTypeID INT, key TEXT, libraryID INT, dateModified TEXT);",
            "INSERT INTO items VALUES (10, 1, 'USER0010', 1, '2026-01-01'), (20, 1, 'GRP00020', 2, '2026-01-02'), (21, 1, 'GRP00021', 2, '2026-01-03');",
            "CREATE TABLE fieldsCombined (fieldID INTEGER PRIMARY KEY, fieldName TEXT);",
            "INSERT INTO fieldsCombined VALUES (1, 'title'), (2, 'date'), (3, 'publicationTitle');",
            "CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY, value TEXT);",
            "INSERT INTO itemDataValues VALUES (1, 'Personal Study'), (2, '2020'), (3, 'Group Graph Algorithms'), (4, '2022'), (5, 'Group Matrix Solvers'), (6, '2023'), (7, 'Journal of Systems Engineering');",
            "CREATE TABLE itemData (itemID INT, fieldID INT, valueID INT);",
            "INSERT INTO itemData VALUES (10, 1, 1), (10, 2, 2), (20, 1, 3), (20, 2, 4), (20, 3, 7), (21, 1, 5), (21, 2, 6), (21, 3, 7);",
            "CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT);",
            "INSERT INTO creatorTypes VALUES (1, 'author');",
            "CREATE TABLE creators (creatorID INTEGER PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT);",
            "INSERT INTO creators VALUES (1, 'Ada', 'Lovelace', 0), (2, 'Alice', 'Smith', 0), (3, 'Bob', 'Zhang', 0);",
            "CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);",
            "INSERT INTO itemCreators VALUES (10, 1, 1, 0), (20, 2, 1, 0), (21, 3, 1, 0);"
        );
        let conn =
            crate::cite_cmds::open_test_sqlite(&db_path).expect("open MCP test group sqlite db");
        conn.execute_batch(sql)
            .expect("seed MCP test group sqlite fixture");

        apply_new(&path, "blank", "a4", Some("Wave3"), Some("Tester"), false).unwrap();
        {
            let entry = wordx_cite::BibEntry {
                key: "BADLANG1".to_string(),
                uri: "http://zotero.org/users/100/items/BADLANG1".to_string(),
                title: "中文排版方法".to_string(),
                first_author: "王".to_string(),
                year: "2024".to_string(),
                csl_json: serde_json::json!({
                    "id": "BADLANG1",
                    "type": "article-journal",
                    "title": "中文排版方法",
                    "author": [{ "family": "王", "given": "明" }],
                    "issued": { "date-parts": [[2024]] },
                    "language": "chinese"
                }),
            };
            let z_field =
                wordx_cite::ZoteroLiveBuilder::build_field_xml("cidW3", &[entry], "[1]", true)
                    .unwrap()
                    .replace("><w:t>[1]</w:t>", "><w:t>[99]</w:t>");
            let mut pkg = DocxPackage::open(&path).unwrap();
            pkg.set_part_string(
                "word/document.xml",
                &format!(
                    concat!(
                        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                        r#"<w:p><w:r><w:t>Claim </w:t></w:r><w:ins w:id="1" w:author="Ed" w:date="2026-12-01T00:00:00Z">{z_field}</w:ins><w:r><w:t> and (Smith, 2022).</w:t></w:r></w:p>"#,
                        r#"<w:p><w:r><w:t>Target</w:t></w:r></w:p>"#,
                        r#"<w:p><w:r><w:t>References</w:t></w:r></w:p>"#,
                        r#"<w:p><w:r><w:t>[1] 王明. 中文排版方法, 2024.</w:t></w:r></w:p>"#,
                        r#"<w:sectPr/></w:body></w:document>"#,
                    ),
                    z_field = z_field
                ),
            );
            commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();
        }

        let p = path.display().to_string();
        let db_s = db_path.display().to_string();
        let bib_s = bib_path.display().to_string();
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_cite_db_info", "arguments": { "db": &db_s, "list_libraries": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_cite_search", "arguments": { "query": "Graph", "db": &db_s, "library": "Shared Lab" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_cite_audit", "arguments": { "file": &p } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "action": "import", "files": [&bib_s], "auto_language": true, "dry_run": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "file": &p, "action": "repair", "unwrap_track_hazards": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": { "name": "wordx_cite_inject", "arguments": { "file": &p, "para": "p1", "keys": ["GRP00020"], "db": &db_s, "group": "987654" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 8, "method": "tools/call",
                "params": { "name": "wordx_cite_edit", "arguments": { "file": &p, "field": "1", "append_keys": ["GRP00021"], "db": &db_s, "library": "Shared Lab" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 9, "method": "tools/call",
                "params": { "name": "wordx_cite_edit", "arguments": { "file": &p, "action": "relink", "db": &db_s, "library": "Shared Lab", "style": "nature" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p, "target": "harden_bib_style", "latin_font": "Times New Roman", "cjk_font": "SimSun", "hanging_indent": 420 } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 11, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p, "target": "harden_bib_style", "latin_font": "Times New Roman", "cjk_font": "SimSun", "hanging_indent": 420 } }
            }),
        );

        let mut out_buf = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out_buf,
            &sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out_buf)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 11);
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);

        let parse_text = |idx: usize| -> Value {
            serde_json::from_str(resps[idx]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap()
        };

        let db_val = parse_text(1);
        assert_eq!(db_val["libraries"].as_array().unwrap().len(), 2);

        let search_val = parse_text(2);
        assert_eq!(
            search_val["hits"][0]["uri"],
            "http://zotero.org/groups/987654/items/GRP00020"
        );

        let audit_val = parse_text(3);
        assert!(audit_val["modified_lock_count"].as_u64().unwrap() >= 1);
        let finding_codes: Vec<&str> = audit_val["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["code"].as_str())
            .collect();
        assert!(finding_codes.contains(&"ZOTERO_LANGUAGE_NON_BCP47"));
        assert!(finding_codes.contains(&"ZOTERO_MODIFIED_LOCK"));

        let imp_val = parse_text(4);
        assert_eq!(imp_val["total_parsed"], 1);
        assert_eq!(imp_val["dry_run"], true);

        let rep_val = parse_text(5);
        assert_eq!(
            rep_val["report"]["unwrapped_track_hazards"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        let inj_val = parse_text(6);
        assert_eq!(
            inj_val["uris"][0],
            "http://zotero.org/groups/987654/items/GRP00020"
        );

        let edit_val = parse_text(7);
        assert_eq!(edit_val["report"]["item_keys"].as_array().unwrap().len(), 2);

        let relink_val = parse_text(8);
        assert_eq!(relink_val["report"]["markers_relinked"], 1);

        let bib1 = parse_text(9);
        assert_eq!(
            bib1["styles_updated"].as_u64().unwrap() + bib1["styles_created"].as_u64().unwrap(),
            1
        );

        let bib2 = parse_text(10);
        assert_eq!(bib2["styles_updated"], 0);
        assert_eq!(bib2["styles_created"], 0);

        let after_pkg = DocxPackage::open(&path).unwrap();
        let doc_xml = after_pkg.read_part_string("word/document.xml").unwrap();
        assert!(doc_xml.contains("http://zotero.org/groups/987654/items/GRP00020"));
        assert!(doc_xml.contains("http://zotero.org/groups/987654/items/GRP00021"));
        assert!(
            !after_pkg.has_part("word/settings.xml")
                || !after_pkg
                    .read_part_string("word/settings.xml")
                    .unwrap()
                    .contains("updateFields")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_wave4_md_section_figure_table_unlink_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_wave4_test");
        let dir = _dir_guard.path().to_path_buf();
        let doc_path = dir.join("wave4.docx");
        let doc_s = doc_path.display().to_string();

        let md_src = concat!(
            "---\n",
            "title: Wave Four MCP Test\n",
            "author: Tester\n",
            "---\n\n",
            "# Introduction\n\n",
            "Intro baseline paragraph[^fn1].\n\n",
            "# Methods\n\n",
            "Methods signal paragraph.\n\n",
            "| A | B |\n",
            "| :--- | ---: |\n",
            "| 1 | 2 |\n\n",
            "# References\n\n",
            "1. Reference entry excluded.\n\n",
            "[^fn1]: Synthetic footnote note.\n",
        );

        let img_path = dir.join("wide.png");
        let mut png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png_bytes.extend_from_slice(&1200u32.to_be_bytes());
        png_bytes.extend_from_slice(&600u32.to_be_bytes());
        png_bytes.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
        fs::write(&img_path, &png_bytes).unwrap();
        let img_s = img_path.display().to_string();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();

        // Phase 1: tools/list + wordx_new (inline md) + wordx_read + wordx_search + wordx_stats + wordx_export + wordx_figure_edit(insert) + wordx_figure_list(audit) + wordx_figure_edit(props) + wordx_figure_edit(props noop) + wordx_figure_edit(fix_overflow) + wordx_validate
        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_new", "arguments": { "file": &doc_s, "md": md_src, "force": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": &doc_s, "section": "Methods", "inline_tables": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": &doc_s, "section": "Introduction", "include_notes": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_search", "arguments": { "file": &doc_s, "pattern": "paragraph", "section": "Methods" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": { "name": "wordx_stats", "arguments": { "file": &doc_s, "body_only": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": { "name": "wordx_export", "arguments": { "file": &doc_s, "action": "md", "section": "Methods", "include_comments": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 8, "method": "tools/call",
                "params": { "name": "wordx_figure_edit", "arguments": { "file": &doc_s, "action": "insert", "image": &img_s, "anchor": "Methods signal", "width_cm": 15.0 } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 9, "method": "tools/call",
                "params": { "name": "wordx_figure_list", "arguments": { "file": &doc_s, "audit": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                "params": { "name": "wordx_figure_edit", "arguments": { "file": &doc_s, "action": "props", "index": 0, "descr": "Synthetic diagram", "title": "Fig 1", "width_cm": 22.0, "allow_overflow": true, "wrap": "square", "align": "center" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 11, "method": "tools/call",
                "params": { "name": "wordx_figure_edit", "arguments": { "file": &doc_s, "action": "props", "index": 0, "descr": "Synthetic diagram", "title": "Fig 1", "wrap": "square", "align": "center" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 12, "method": "tools/call",
                "params": { "name": "wordx_figure_edit", "arguments": { "file": &doc_s, "action": "fix_overflow" } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 12);
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);

        let parse_ok = |i: usize| -> Value {
            assert_eq!(
                resps[i]["result"]["isError"], false,
                "step {} failed: {}",
                i, resps[i]
            );
            serde_json::from_str(resps[i]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap()
        };

        let new_val = parse_ok(1);
        assert!(new_val["markdown"]["footnotes_inserted"].as_u64().unwrap() >= 1);

        let read_methods = parse_ok(2);
        let texts: Vec<&str> = read_methods["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|it| it["text"].as_str())
            .collect();
        assert!(texts.iter().any(|t| *t == "| A | B |"));
        assert!(texts.iter().any(|t| *t == "| 1 | 2 |"));

        let read_intro = parse_ok(3);
        assert_eq!(
            read_intro["items"][1]["notes"][0],
            "[fn1] Synthetic footnote note."
        );

        let search_methods = parse_ok(4);
        assert_eq!(search_methods["total"], 1);

        let stats_body = parse_ok(5);
        assert!(stats_body["excluded_paragraphs"].as_u64().unwrap() >= 1);

        let exp_md = parse_ok(6);
        let md_str = exp_md["markdown"].as_str().unwrap();
        assert!(md_str.contains("# Methods"));
        assert!(!md_str.contains("Intro baseline"));

        let _ins_fig = parse_ok(7);
        let audit1 = parse_ok(8);
        assert_eq!(audit1["missing_alt_text_count"], 1);
        assert!(
            audit1["figures"][0]["issues"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["code"] == "FIGURE_MISSING_ALT_TEXT")
        );

        let props1 = parse_ok(9);
        assert_eq!(props1["modified"], true);
        assert_eq!(props1["descr_updated"], true);
        assert_eq!(props1["wrap_updated"], true);
        assert_eq!(props1["align_updated"], true);

        let props_noop = parse_ok(10);
        assert_eq!(props_noop["modified"], false);

        let fix_ov = parse_ok(11);
        assert_eq!(fix_ov["report"]["modified"], true);
        assert_eq!(fix_ov["report"]["fixed_count"], 1);

        // Phase 2: inject a Zotero BREF + PREF fixture and verify wordx_cite_unlink + wordx_validate
        let unlink_src = dir.join("unlink_src.docx");
        let unlink_out = dir.join("unlink_out.docx");
        apply_new(&unlink_src, "blank", "a4", Some("U"), Some("A"), true).unwrap();
        {
            let mut pkg = DocxPackage::open(&unlink_src).unwrap();
            let ct = pkg.read_part_string("[Content_Types].xml").unwrap();
            pkg.set_part_string(
                "[Content_Types].xml",
                &ct.replace(
                    "</Types>",
                    r#"<Override PartName="/docProps/custom.xml" ContentType="application/vnd.openxmlformats-officedocument.custom-properties+xml"/></Types>"#,
                ),
            );
            let rr = pkg.read_part_string("_rels/.rels").unwrap();
            pkg.set_part_string(
                "_rels/.rels",
                &rr.replace(
                    "</Relationships>",
                    r#"<Relationship Id="rIdC" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/custom-properties" Target="docProps/custom.xml"/></Relationships>"#,
                ),
            );
            pkg.set_part_string(
                "docProps/custom.xml",
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes"><property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="ZOTERO_PREF_1"><vt:lpwstr>x</vt:lpwstr></property></Properties>"#,
            );
            pkg.set_part_string(
                "word/document.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                    r#"<w:bookmarkStart w:id="1" w:name="ZOTERO_BREF_xyz"/>"#,
                    r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                    r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1","citationItems":[{"id":1}]} </w:instrText></w:r>"#,
                    r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
                    r#"<w:r><w:t>1</w:t></w:r>"#,
                    r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
                    r#"<w:bookmarkEnd w:id="1"/>"#,
                    r#"</w:p><w:sectPr/></w:body></w:document>"#,
                ),
            );
            commit_package(
                &mut pkg,
                &unlink_src,
                &unlink_src,
                false,
                CommitOptions::default(),
            )
            .unwrap();
        }

        let u_src_s = unlink_src.display().to_string();
        let u_out_s = unlink_out.display().to_string();
        let reqs2 = format!(
            "{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 20, "method": "tools/call",
                "params": { "name": "wordx_cite_unlink", "arguments": { "file": &u_src_s, "output": &u_out_s, "kinds": "zotero" } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 21, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &u_out_s } }
            }),
        );
        let mut out2 = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs2.as_bytes()),
            &mut out2,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps2: Vec<Value> = String::from_utf8(out2)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let u_val: Value =
            serde_json::from_str(resps2[0]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(u_val["fields_unlinked"], 1);
        assert_eq!(u_val["bookmarks_unlinked"], 1);
        assert_eq!(u_val["prefs_removed"], 1);
        let v_val: Value =
            serde_json::from_str(resps2[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(v_val["ok"], true);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_keeps_exact_50_tools_and_wires_fit_text_clear_char_spacing_and_pt_strings() {
        let defs = tool_definitions();
        assert_eq!(defs.len(), 50);

        let table_edit_schema = defs
            .iter()
            .find(|d| d["name"] == "wordx_table_edit")
            .expect("wordx_table_edit tool");
        assert_eq!(
            table_edit_schema["inputSchema"]["properties"]["fit_text"]["type"],
            "boolean"
        );

        let format_apply_schema = defs
            .iter()
            .find(|d| d["name"] == "wordx_format_apply")
            .expect("wordx_format_apply tool");
        assert_eq!(
            format_apply_schema["inputSchema"]["properties"]["clear_char_spacing"]["type"],
            "boolean"
        );
        assert_eq!(
            format_apply_schema["inputSchema"]["properties"]["space_before"]["type"],
            json!(["number", "string"])
        );

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_v14_wire");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("doc.docx");
        crate::commands::apply_new(&path, "blank", "a4", Some("MCP"), Some("Tester"), false)
            .unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:r><w:rPr><w:spacing w:val="20"/><w:w w:val="80"/></w:rPr><w:t>P0</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:rPr><w:spacing w:val="15"/></w:rPr><w:t>P1</w:t></w:r></w:p>"#,
                r#"<w:tbl><w:tr><w:tc><w:tcPr><w:tcFitText/></w:tcPr><w:p><w:r><w:t>C0</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let opts = McpOptions::default();
        let cfg = WordxConfig::default();
        let p_s = path.display().to_string();
        let reqs = format!(
            "{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_table_edit", "arguments": { "file": &p_s, "action": "props", "table": 0, "rows": "0-0", "fit_text": false } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "text", "para": "p0,p1", "clear_char_spacing": true } }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "para", "range": "p0-p1", "space_before": "0pt", "space_after": "6pt" } }
            }),
        );
        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 3);
        for (i, r) in resps.iter().enumerate() {
            assert!(r.get("error").is_none(), "req {i} failed: {r}");
        }

        let after = DocxPackage::open(&path).unwrap();
        let xml = after.read_part_string("word/document.xml").unwrap();
        assert!(!xml.contains("<w:tcFitText/>"));
        assert!(!xml.contains("<w:spacing w:val="));
        assert!(!xml.contains("<w:w w:val="));
        assert!(xml.contains(r#"w:before="0""#));
        assert!(xml.contains(r#"w:after="120""#));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_issues_271_272_275_276_end_to_end_and_tool_count_50() {
        let defs = tool_definitions();
        assert_eq!(defs.len(), 50);
        let fmt_schema = defs
            .iter()
            .find(|d| d["name"] == "wordx_format_apply")
            .unwrap();
        assert_eq!(
            fmt_schema["inputSchema"]["properties"]["from"]["type"],
            "string"
        );
        assert_eq!(
            fmt_schema["inputSchema"]["properties"]["to"]["type"],
            "string"
        );
        assert!(!tool_is_mutating(
            "wordx_format_apply",
            &json!({ "target": "text", "replace_font": "Old=New", "dry_run": true })
        ));

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_271_276");
        let dir = _dir_guard.path().to_path_buf();
        let outside_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_276_outside");
        let outside_json = outside_guard.path().join("outside_items.json");
        fs::write(&outside_json, "[]").unwrap();

        let doc_path = dir.join("paper.docx");
        crate::commands::apply_new(
            &doc_path,
            "blank",
            "a4",
            Some("MCP276"),
            Some("Tester"),
            false,
        )
        .unwrap();

        let cite_json = json!({
            "citationID": "mcp276c1",
            "properties": { "formattedCitation": "[1]", "plainCitation": "[1]", "noteIndex": 0 },
            "citationItems": [{
                "id": "MCPKEY01",
                "uris": ["http://zotero.org/users/99999/items/MCPKEY01"],
                "itemData": {
                    "id": "MCPKEY01",
                    "type": "article-journal",
                    "title": "Synthetic MCP Study",
                    "language": "zh-CN",
                    "author": [{ "family": "Zhao", "given": "Ming" }],
                    "issued": { "date-parts": [[2025]] },
                    "container-title": "Journal of MCP"
                }
            }],
            "schema": "https://github.com/citation-style-language/schema/raw/master/csl-citation.json"
        });
        let instr_cite = wordx_span::escape_xml_text(&format!(
            " ADDIN ZOTERO_ITEM CSL_CITATION {} ",
            serde_json::to_string(&cite_json).unwrap()
        ));
        let instr_bibl = wordx_span::escape_xml_text(
            r#" ADDIN ZOTERO_BIBL {"uncited":[],"omitted":[],"custom":[]} CSL_BIBLIOGRAPHY "#,
        );
        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            &format!(
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                    r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:keepNext/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:rPr><w:rFonts w:ascii="GarbledOldFont"/></w:rPr><w:t>Heading One</w:t></w:r></w:p>"#,
                    r#"<w:p><w:r><w:t>Claim </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve">{}</w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>[1]</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                    r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve">{}</w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Placeholder</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                    r#"<w:p><w:r><w:t>参考文献</w:t></w:r></w:p>"#,
                    r#"<w:p><w:r><w:rPr><w:sz w:val="21"/></w:rPr><w:t>[1] 赵明. 模拟测试[J]. 测试学报, 2025.</w:t></w:r></w:p>"#,
                    r#"<w:p><w:r><w:rPr><w:sz w:val="21"/></w:rPr><w:t>Zhao M. Synthetic test[J]. Journal of Tests, 2025.</w:t></w:r></w:p>"#,
                    r#"<w:sectPr/></w:body></w:document>"#,
                ),
                instr_cite, instr_bibl
            ),
        );
        pkg.set_part_string(
            "word/fontTable.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:font w:name="GarbledOldFont"/>"#,
                r#"<w:font w:name="DeadUnusedFont"/>"#,
                r#"</w:fonts>"#,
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

        // Synthetic SQLite DB for check_db_uri_drift
        let db_path = dir.join("zotero.sqlite");
        {
            let conn = crate::cite_cmds::open_test_sqlite(&db_path).unwrap();
            conn.execute_batch(concat!(
                "CREATE TABLE settings (setting TEXT, key TEXT, value TEXT);",
                "INSERT INTO settings VALUES ('account', 'userID', '99999');",
                "CREATE TABLE itemTypes (itemTypeID INTEGER PRIMARY KEY, typeName TEXT);",
                "INSERT INTO itemTypes VALUES (1, 'journalArticle');",
                "CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY);",
                "CREATE TABLE items (itemID INTEGER PRIMARY KEY, itemTypeID INT, key TEXT, dateModified TEXT);",
                "INSERT INTO items VALUES (1, 1, 'MCPKEY01', '2026-01-01');",
                "CREATE TABLE fieldsCombined (fieldID INTEGER PRIMARY KEY, fieldName TEXT);",
                "INSERT INTO fieldsCombined VALUES (1, 'title'), (2, 'date');",
                "CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY, value TEXT);",
                "INSERT INTO itemDataValues VALUES (1, 'Synthetic MCP Study'), (2, '2025');",
                "CREATE TABLE itemData (itemID INT, fieldID INT, valueID INT);",
                "INSERT INTO itemData VALUES (1, 1, 1), (1, 2, 2);",
                "CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT);",
                "INSERT INTO creatorTypes VALUES (1, 'author');",
                "CREATE TABLE creators (creatorID INTEGER PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT);",
                "INSERT INTO creators VALUES (1, 'Ming', 'ZHAO', 0);",
                "CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);",
                "INSERT INTO itemCreators VALUES (1, 1, 1, 0);",
            ))
            .unwrap();
        }

        let items_json_path = dir.join("items.json");
        fs::write(
            &items_json_path,
            serde_json::to_string(&json!([{
                "id": "MCPKEY01",
                "type": "article-journal",
                "title": "Updated MCP Study",
                "language": "zh-CN",
                "author": [{ "family": "Zhao", "given": "Ming" }],
                "issued": { "date-parts": [[2025]] },
                "container-title": "Journal of MCP"
            }]))
            .unwrap(),
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let opts = McpOptions::default();
        let cfg = WordxConfig::default();
        let p_s = doc_path.display().to_string();
        let db_s = db_path.display().to_string();
        let items_s = items_json_path.display().to_string();
        let outside_s = outside_json.display().to_string();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
            // 1. Issue #271: mutually exclusive first_line + hanging errors cleanly
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "para", "para": "p0", "first_line": "2ch", "hanging": "2ch" } }
            }),
            // 2. Issue #275: wordx_read with para (unsorted with duplicates)
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_read", "arguments": { "file": &p_s, "para": "p3,p0,p0" } }
            }),
            // 3. Issue #272: insert_paragraph default strips keepNext/outlineLvl
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_edit_insert_paragraph", "arguments": { "file": &p_s, "para": "p0", "text": "Inserted Body" } }
            }),
            // 4. Issue #272: insert_paragraph preserve_heading_props=true keeps keepNext/outlineLvl
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_edit_insert_paragraph", "arguments": { "file": &p_s, "para": "p0", "text": "Inserted Heading", "preserve_heading_props": true } }
            }),
            // 5. Issue #276: format_apply text replace_font
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "text", "replace_font": "GarbledOldFont=SimSun" } }
            }),
            // 6. Issue #276: format_apply clean_unused_fonts
            json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "clean_unused_fonts" } }
            }),
            // 7. Issue #276: format_apply harden_bib_style with size + keep_next_bilingual
            json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "harden_bib_style", "size": "六号", "keep_next_bilingual": true } }
            }),
            // 8. Issue #276: cite_audit with check_db_uri_drift=true
            json!({
                "jsonrpc": "2.0", "id": 8, "method": "tools/call",
                "params": { "name": "wordx_cite_audit", "arguments": { "file": &p_s, "db": &db_s, "check_db_uri_drift": true } }
            }),
            // 9. Issue #276: cite_sync_preview action=sync with author_case=title
            json!({
                "jsonrpc": "2.0", "id": 9, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "file": &p_s, "action": "sync", "style_mode": "gbt7714-numeric", "with_bib": true, "author_case": "title" } }
            }),
            // 10. Issue #276: cite_sync_preview action=sync_itemdata rejects out-of-sandbox from_json
            json!({
                "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "file": &p_s, "action": "sync_itemdata", "from_json": &outside_s } }
            }),
            // 11. Issue #276: cite_sync_preview action=sync_itemdata with in-sandbox from_json + detach_stale_uris
            json!({
                "jsonrpc": "2.0", "id": 11, "method": "tools/call",
                "params": { "name": "wordx_cite_sync_preview", "arguments": { "file": &p_s, "action": "sync_itemdata", "from_json": &items_s, "detach_stale_uris": true } }
            }),
            // 12. Issue #276: format_apply target=text accepts numeric size (12 -> 24 half-pt)
            json!({
                "jsonrpc": "2.0", "id": 12, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "text", "para": "p0", "size": 12 } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 12);

        let parse_text = |idx: usize| -> Value {
            serde_json::from_str(resps[idx]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap()
        };

        // 1. Issue #271 error surfaced cleanly
        let err1 = resps[0]["result"]["content"][0]["text"]
            .as_str()
            .or_else(|| resps[0]["error"]["message"].as_str())
            .unwrap_or("");
        assert!(
            resps[0]["result"]["isError"] == json!(true) || resps[0].get("error").is_some(),
            "expected error for req 1: {}",
            resps[0]
        );
        assert!(err1.contains("mutually exclusive"), "req 1: {}", resps[0]);

        // 2. Issue #275 wordx_read para returns sorted, deduplicated p0, p3
        let read_val = parse_text(1);
        let read_items = read_val["items"].as_array().unwrap();
        assert_eq!(read_items.len(), 2);
        assert_eq!(read_items[0]["index"], 0);
        assert_eq!(read_items[1]["index"], 3);

        // 3..9, 11 & 12 succeeded without error
        for idx in [2, 3, 4, 5, 6, 7, 8, 10, 11] {
            assert!(
                resps[idx].get("error").is_none() && resps[idx]["result"]["isError"] != json!(true),
                "req {} failed: {}",
                idx + 1,
                resps[idx]
            );
        }

        // 6. clean_unused_fonts removed DeadUnusedFont
        let clean_val = parse_text(5);
        assert_eq!(clean_val["removed_fonts"], json!(["DeadUnusedFont"]));

        // 7. harden_bib_style returned paragraphs report with keep_next_added >= 1
        let bib_val = parse_text(6);
        assert!(
            bib_val["paragraphs"]["keep_next_added"]
                .as_u64()
                .unwrap_or(0)
                >= 1,
            "bib_val={bib_val}"
        );

        // 8. cite_audit check_db_uri_drift detected ZOTERO_DB_URI_DRIFT
        let audit_val = parse_text(7);
        assert!(
            audit_val["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["code"] == "ZOTERO_DB_URI_DRIFT"),
            "audit_val={audit_val}"
        );

        // 10. out-of-sandbox from_json rejected
        assert!(
            resps[9]["result"]["isError"] == json!(true) || resps[9].get("error").is_some(),
            "expected sandbox error for out-of-sandbox from_json: {}",
            resps[9]
        );

        // 11. sync_itemdata updated itemData and detached stale URI
        let sid_val = parse_text(10);
        assert_eq!(sid_val["report"]["fields_updated"], 1);
        assert_eq!(sid_val["report"]["uris_detached"], 1);

        // Verify final XML state on disk
        let after = DocxPackage::open(&doc_path).unwrap();
        let final_doc = after.read_part_string("word/document.xml").unwrap();
        let final_idx = DocumentIndex::parse(&final_doc).unwrap();
        // p0 = Heading One (size 12 -> 24 half-pt), p1 = Inserted Heading (preserve=true), p2 = Inserted Body (default=false)
        let p0_xml = final_idx.paragraphs[0].span.slice(&final_doc);
        assert!(p0_xml.contains(r#"w:sz w:val="24""#), "{p0_xml}");
        let p1_xml = final_idx.paragraphs[1].span.slice(&final_doc);
        let p2_xml = final_idx.paragraphs[2].span.slice(&final_doc);
        assert!(
            p1_xml.contains("keepNext") && p1_xml.contains("outlineLvl"),
            "{p1_xml}"
        );
        assert!(
            !p2_xml.contains("keepNext") && !p2_xml.contains("outlineLvl"),
            "{p2_xml}"
        );
        assert!(!final_doc.contains("GarbledOldFont"));
        assert!(final_doc.contains("SimSun"));
        assert!(
            final_doc.contains("Zhao M. Synthetic MCP Study"),
            "{final_doc}"
        );
        assert!(!final_doc.contains("ZHAO M"), "{final_doc}");
        assert!(final_doc.contains("Updated MCP Study"));
        assert!(final_doc.contains("http://zotero.org/users/local/0/items/MCPKEY01"));
    }

    fn try_create_test_symlink(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            match std::os::windows::fs::symlink_file(target, link) {
                Ok(()) => true,
                Err(e)
                    if matches!(e.raw_os_error(), Some(1 | 1314))
                        || matches!(
                            e.kind(),
                            std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
                        ) =>
                {
                    false
                }
                Err(e) => panic!("unexpected symlink_file error: {e}"),
            }
        }
    }

    #[test]
    fn mcp_issue_280_bbt_url_ssrf_and_crlf_validation() {
        assert_eq!(tool_definitions().len(), 50);

        for ok in [
            "127.0.0.1:23119",
            "127.0.0.1",
            "http://127.0.0.1:23119",
            "http://127.0.0.1/",
            "http://127.0.0.1:23119/better-bibtex/json-rpc",
            "http://localhost:23119/better-bibtex/cayw",
            "http://LOCALHOST:23119/better-bibtex/json-rpc",
            "[::1]",
            "[::1]:23119",
            "http://[::1]:23119/better-bibtex/json-rpc",
        ] {
            assert!(
                validate_mcp_bbt_url(ok).is_ok(),
                "expected valid bbt_url for {ok:?}"
            );
        }

        for bad in [
            "",
            "http://127.0.0.1:23119/better-bibtex/json-rpc\r\nX-Injected: 1",
            "http://127.0.0.1:23119/better-bibtex/json-rpc\nHost: evil.com",
            "http://127.0.0.1:23119\t/better-bibtex/json-rpc",
            "http://127.0.0.1:23119 /better-bibtex/json-rpc",
            "https://127.0.0.1:23119/better-bibtex/json-rpc",
            "ftp://127.0.0.1:23119/better-bibtex/json-rpc",
            "http://169.254.169.254/latest/meta-data/",
            "http://example.com/better-bibtex/json-rpc",
            "http://127.0.0.2:23119/better-bibtex/json-rpc",
            "http://0.0.0.0:23119/better-bibtex/json-rpc",
            "http://[::ffff:127.0.0.1]:23119/better-bibtex/json-rpc",
            "http://evil.com@127.0.0.1:23119/better-bibtex/json-rpc",
            "http://127.0.0.1:23119?evil=1",
            "http://127.0.0.1:23119#frag",
            "127.0.0.1:0",
            "127.0.0.1:65536",
            "127.0.0.1:abc",
            "127.0.0.1:",
            "http://127.0.0.1:23119/admin",
            "http://127.0.0.1:23119/better-bibtex-evil",
            "http://127.0.0.1:23119/better-bibtex/../admin",
            "中文测试",
            "éééé",
            "ab中文测试",
        ] {
            let err = validate_mcp_bbt_url(bad).unwrap_err();
            assert_eq!(
                classify_mcp_error(&err),
                McpErrorCode::PathDenied,
                "expected PATH_DENIED for {bad:?}: {err}"
            );
        }

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_280_bbt_guard");
        let dir = _dir_guard.path().to_path_buf();
        let doc_path = dir.join("paper.docx");
        create_doc_with_para(&doc_path, "Paper", "Claim one");
        let doc_s = doc_path.display().to_string();
        let cfg = WordxConfig::default();

        // Search under --read-only must still reject bad bbt_url with PATH_DENIED.
        let ro_sandbox = McpSandbox::new(std::slice::from_ref(&dir), true).unwrap();
        let ro_req = format!(
            "{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_search",
                    "arguments": { "query": "test", "bbt": true, "bbt_url": "http://169.254.169.254/latest/meta-data/" }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_search",
                    "arguments": { "query": "test", "bbt": false, "bbt_url": "http://127.0.0.1:23119/better-bibtex/json-rpc\r\nEvil: 1" }
                }
            }),
        );
        let mut ro_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(ro_req.as_bytes()),
            &mut ro_out,
            &ro_sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let ro_resps: Vec<Value> = String::from_utf8(ro_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(ro_resps.len(), 2);
        for r in &ro_resps {
            assert_eq!(r["result"]["isError"], true, "{r}");
            assert_eq!(
                r["result"]["structuredContent"]["code"], "PATH_DENIED",
                "{r}"
            );
        }

        // Inject must reject bad bbt_url before touching cite_cmds.
        let rw_sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let rw_req = format!(
            "{}\n",
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_inject",
                    "arguments": {
                        "file": &doc_s,
                        "anchor": "Claim one",
                        "keys": ["@Smith2024"],
                        "bbt": true,
                        "bbt_url": "https://127.0.0.1:23119/better-bibtex/json-rpc"
                    }
                }
            })
        );
        let mut rw_out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(rw_req.as_bytes()),
            &mut rw_out,
            &rw_sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let rw_resp: Value =
            serde_json::from_str(String::from_utf8(rw_out).unwrap().trim()).unwrap();
        assert_eq!(rw_resp["result"]["isError"], true, "{rw_resp}");
        assert_eq!(
            rw_resp["result"]["structuredContent"]["code"], "PATH_DENIED",
            "{rw_resp}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_issue_281_style_ref_symlinks_and_cache_invalidation() {
        assert_eq!(tool_definitions().len(), 50);

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_281_sandbox");
        let dir = _dir_guard.path().to_path_buf();
        let _outside_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_281_outside");
        let outside_dir = _outside_guard.path().to_path_buf();

        let outside_csl = outside_dir.join("outside-style.csl");
        fs::write(
            &outside_csl,
            concat!(
                r#"<?xml version="1.0" encoding="utf-8"?>"#,
                r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0">"#,
                r#"<info><title>Outside Style</title><id>http://example.com/outside</id>"#,
                r#"<category citation-format="numeric"/></info><citation><layout/></citation></style>"#,
            ),
        )
        .unwrap();

        let doc_path = dir.join("paper.docx");
        create_doc_with_para(&doc_path, "Paper", "Intro text");

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();

        // 1. Untrimmed & lexical style_ref checks
        assert_eq!(
            validate_mcp_style_ref("  nature  ", &sandbox).unwrap(),
            "nature"
        );
        assert_eq!(
            validate_mcp_style_ref("  http://www.zotero.org/styles/nature  ", &sandbox).unwrap(),
            "http://www.zotero.org/styles/nature"
        );
        let dotdot_outside = dir
            .join("..")
            .join(outside_dir.file_name().unwrap())
            .join("outside-style.csl");
        for blocked_ref in [
            format!("  {}  ", outside_csl.display()),
            format!("  {}  ", dotdot_outside.display()),
            "../nonexistent_escape.csl".to_string(),
            r"  \\server\share\evil.csl  ".to_string(),
            "  CON  ".to_string(),
        ] {
            let err = validate_mcp_style_ref(&blocked_ref, &sandbox).unwrap_err();
            assert_eq!(
                classify_mcp_error(&err),
                McpErrorCode::PathDenied,
                "expected PATH_DENIED for {blocked_ref:?}: {err}"
            );
        }

        // Verify styles_info and switch_style both block untrimmed outside .csl via server dispatch.
        let padded_outside = format!(" {} ", outside_csl.display());
        let doc_s = doc_path.display().to_string();
        let reqs_style = format!(
            "{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": { "action": "styles_info", "style_ref": &padded_outside }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": { "action": "switch_style", "file": &doc_s, "style": &padded_outside }
                }
            }),
        );
        let mut out_style = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs_style.as_bytes()),
            &mut out_style,
            &sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let resps_style: Vec<Value> = String::from_utf8(out_style)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps_style.len(), 2);
        for r in &resps_style {
            assert_eq!(r["result"]["isError"], true, "{r}");
            assert_eq!(
                r["result"]["structuredContent"]["code"], "PATH_DENIED",
                "{r}"
            );
        }

        // 2. Dangling & child symlink write protections
        let outside_nonexistent = outside_dir.join("dangling_target.docx");
        let dangling_link = dir.join("dangling.docx");
        if try_create_test_symlink(&outside_nonexistent, &dangling_link) {
            let err = sandbox.check_write_path(&dangling_link).unwrap_err();
            assert!(
                err.contains("symbolic link"),
                "expected symlink denial: {err}"
            );
            assert_eq!(classify_mcp_error(&err), McpErrorCode::PathDenied);
            assert!(!outside_nonexistent.exists());

            // wordx_cite_list output symlink check
            let cite_link = dir.join("cite_out.bib");
            let outside_bib = outside_dir.join("pwned.bib");
            if try_create_test_symlink(&outside_bib, &cite_link) {
                let cite_link_s = cite_link.display().to_string();
                let req_cite = format!(
                    "{}\n",
                    json!({
                        "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                        "params": {
                            "name": "wordx_cite_list",
                            "arguments": { "file": &doc_s, "export": "bib", "output": &cite_link_s }
                        }
                    })
                );
                let mut out_cite = Vec::new();
                run_mcp_server_with_opts(
                    Cursor::new(req_cite.as_bytes()),
                    &mut out_cite,
                    &sandbox,
                    &McpOptions::default(),
                    &cfg,
                )
                .unwrap();
                let resp_cite: Value =
                    serde_json::from_str(String::from_utf8(out_cite).unwrap().trim()).unwrap();
                assert_eq!(resp_cite["result"]["isError"], true, "{resp_cite}");
                assert_eq!(
                    resp_cite["result"]["structuredContent"]["code"], "PATH_DENIED",
                    "{resp_cite}"
                );
                assert!(!outside_bib.exists());
            }

            // doc_cmds::apply_export_md_with_opts symlink out_md & media file guards
            let md_link = dir.join("out_link.md");
            let outside_md = outside_dir.join("pwned.md");
            if try_create_test_symlink(&outside_md, &md_link) {
                let err_md = apply_export_md_with_opts(
                    &doc_path,
                    Some(&md_link),
                    None,
                    "final",
                    false,
                    false,
                    None,
                )
                .unwrap_err();
                assert!(err_md.contains("symbolic link"), "{err_md}");
                assert!(!outside_md.exists());
            }

            let media_doc = dir.join("with_media.docx");
            apply_new(&media_doc, "blank", "a4", Some("Media"), Some("T"), false).unwrap();
            let img_src = dir.join("sample.png");
            fs::write(
                &img_src,
                [
                    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49,
                    0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06,
                    0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44,
                    0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D,
                    0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42,
                    0x60, 0x82,
                ],
            )
            .unwrap();
            let mut mpkg = DocxPackage::open(&media_doc).unwrap();
            crate::figure_cmds::apply_figure_insert_with_opts(
                &mut mpkg,
                &img_src,
                None,
                None,
                None,
                None,
                None,
                None,
                wordx_review::FigureWrapMode::default(),
                wordx_review::FigureHAlign::default(),
            )
            .unwrap();
            commit_package(
                &mut mpkg,
                &media_doc,
                &media_doc,
                false,
                CommitOptions::default(),
            )
            .unwrap();

            let media_dir = dir.join("media_out");
            fs::create_dir_all(&media_dir).unwrap();
            let media_link = media_dir.join("image1.png");
            let outside_png = outside_dir.join("pwned.png");
            if try_create_test_symlink(&outside_png, &media_link) {
                let err_media = apply_export_md_with_opts(
                    &media_doc,
                    None,
                    Some(&media_dir),
                    "final",
                    false,
                    false,
                    None,
                )
                .unwrap_err();
                assert!(err_media.contains("symbolic link"), "{err_media}");
                assert!(!outside_png.exists());
            }
        }

        // 3. McpDocCache empty/lexical early return & invalidate_cache_after_tool for target / out_dir
        let mut cache = McpDocCache::new();
        // Empty cache + UNC/DOS paths must return early without error or canonicalize.
        cache.invalidate_path(Path::new(r"\\server\share\nonexistent.docx"));
        cache.invalidate_prefix(Path::new("CON"));
        assert_eq!(cache.cache_stats().entries, 0);

        // Populate cache with a doc and verify UNC/DOS invalidation keeps it intact, while target & out_dir invalidate it.
        let tgt_doc = dir.join("target_doc.docx");
        create_doc_with_para(&tgt_doc, "Old Title", "Body text");
        let _ = cache.get_or_load(&tgt_doc).unwrap();
        assert_eq!(cache.cache_stats().entries, 1);
        cache.invalidate_path(Path::new(r"\\server\share\doc.docx"));
        cache.invalidate_prefix(Path::new("NUL"));
        assert_eq!(cache.cache_stats().entries, 1);

        invalidate_cache_after_tool(
            &mut cache,
            "wordx_eq_xref",
            &json!({ "action": "sync_frontmatter", "file": &doc_s, "target": tgt_doc.display().to_string() }),
        );
        assert_eq!(cache.cache_stats().entries, 0);

        let split_dir = dir.join("split_cache_dir");
        fs::create_dir_all(&split_dir).unwrap();
        let split_part = split_dir.join("paper_01.docx");
        create_doc_with_para(&split_part, "Split", "Chunk 1");
        let _ = cache.get_or_load(&split_part).unwrap();
        assert_eq!(cache.cache_stats().entries, 1);
        invalidate_cache_after_tool(
            &mut cache,
            "wordx_merge",
            &json!({ "action": "split", "file": &doc_s, "out_dir": split_dir.display().to_string() }),
        );
        assert_eq!(cache.cache_stats().entries, 0);

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside_dir);
    }

    #[test]
    fn mcp_issue_281_no_overwrite_secondary_destinations() {
        assert_eq!(tool_definitions().len(), 50);

        let _dir_guard =
            crate::config::TempDirGuard::create_unique("wordx_mcp_281_overwrite_secondary");
        let dir = _dir_guard.path().to_path_buf();

        let main_doc = dir.join("main.docx");
        let cross_doc = dir.join("cross.docx");
        let target_doc = dir.join("target.docx");
        let target2_doc = dir.join("target2.docx");
        create_doc_with_para(&main_doc, "Main", "See Figure 1 and Table 1.");
        create_doc_with_para(&cross_doc, "Cross", "See Figure 1 and Table 1.");
        create_doc_with_para(&target_doc, "Target", "Old frontmatter");
        create_doc_with_para(&target2_doc, "Target2", "Old frontmatter 2");

        let cross_before = fs::read(&cross_doc).unwrap();
        let target_before = fs::read(&target_doc).unwrap();
        let target2_before = fs::read(&target2_doc).unwrap();

        // Styles dir with pre-existing nature.csl
        let styles_dir = dir.join("styles");
        fs::create_dir_all(&styles_dir).unwrap();
        let existing_csl = styles_dir.join("nature.csl");
        let csl_sentinel = b"<!-- SENTINEL CSL -->";
        fs::write(&existing_csl, csl_sentinel).unwrap();
        let install_src_dir = dir.join("install_src");
        fs::create_dir_all(&install_src_dir).unwrap();
        let install_csl = install_src_dir.join("nature.csl");
        fs::write(
            &install_csl,
            concat!(
                r#"<?xml version="1.0" encoding="utf-8"?>"#,
                r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0">"#,
                r#"<info><title>Nature</title><id>http://www.zotero.org/styles/nature</id>"#,
                r#"<category citation-format="numeric"/></info><citation><layout/></citation></style>"#,
            ),
        )
        .unwrap();

        // Split out_dir with existing main_01.docx
        let split_dir = dir.join("split_out");
        fs::create_dir_all(&split_dir).unwrap();
        let split_existing = split_dir.join("main_01.docx");
        fs::write(&split_existing, b"SPLIT-SENTINEL").unwrap();

        // Export pages dir & extract_media dir with existing files
        let pages_dir = dir.join("pages_out");
        fs::create_dir_all(&pages_dir).unwrap();
        fs::write(pages_dir.join("page-1.png"), b"PNG-SENTINEL").unwrap();
        let media_dir = dir.join("media_out");
        fs::create_dir_all(&media_dir).unwrap();
        fs::write(media_dir.join("image1.png"), b"MEDIA-SENTINEL").unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let no_ow_opts = McpOptions {
            no_overwrite: true,
            ..McpOptions::default()
        };
        let cfg = WordxConfig::default();

        let main_s = main_doc.display().to_string();
        let cross_s = cross_doc.display().to_string();
        let target_s = target_doc.display().to_string();
        let target2_s = target2_doc.display().to_string();
        let fresh1_s = dir.join("fresh1.docx").display().to_string();
        let fresh2_s = dir.join("fresh2.docx").display().to_string();
        let fresh3_s = dir.join("fresh3.docx").display().to_string();
        let fresh_md_s = dir.join("fresh.md").display().to_string();
        let styles_s = styles_dir.display().to_string();
        let install_csl_s = install_csl.display().to_string();
        let split_dir_s = split_dir.display().to_string();
        let empty_split_dir = dir.join("split_empty");
        fs::create_dir_all(&empty_split_dir).unwrap();
        let empty_split_s = empty_split_dir.display().to_string();
        let pages_dir_s = pages_dir.display().to_string();
        let media_dir_s = media_dir.display().to_string();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
            // 1. wordx_figure_edit with fresh output + existing cross_docs
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "wordx_figure_edit",
                    "arguments": {
                        "file": &main_s, "action": "sync", "output": &fresh1_s,
                        "cross_docs": [&cross_s]
                    }
                }
            }),
            // 2. wordx_table_edit with fresh output + existing cross_docs
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_table_edit",
                    "arguments": {
                        "file": &main_s, "action": "sync", "output": &fresh2_s,
                        "cross_docs": [&cross_s]
                    }
                }
            }),
            // 3. wordx_eq_xref sync_frontmatter (single target)
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_eq_xref",
                    "arguments": { "action": "sync_frontmatter", "source": &main_s, "target": &target_s }
                }
            }),
            // 4. wordx_eq_xref sync_frontmatter (targets array)
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {
                    "name": "wordx_eq_xref",
                    "arguments": { "action": "sync_frontmatter", "source": &main_s, "targets": [&target2_s] }
                }
            }),
            // 5. wordx_merge split with force=true in empty dir
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {
                    "name": "wordx_merge",
                    "arguments": { "action": "split", "file": &main_s, "out_dir": &empty_split_s, "force": true }
                }
            }),
            // 6. wordx_merge split with existing main_01.docx in out_dir
            json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": {
                    "name": "wordx_merge",
                    "arguments": { "action": "split", "file": &main_s, "out_dir": &split_dir_s }
                }
            }),
            // 7. wordx_batch with fresh output + op=split force=true
            json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": {
                    "name": "wordx_batch",
                    "arguments": {
                        "file": &main_s,
                        "output": &fresh3_s,
                        "ops": [{ "op": "split", "out_dir": &empty_split_s, "force": true }]
                    }
                }
            }),
            // 8. wordx_cite_sync_preview styles_install colliding with existing nature.csl
            json!({
                "jsonrpc": "2.0", "id": 8, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": { "action": "styles_install", "csl_file": &install_csl_s, "styles_dir": &styles_s }
                }
            }),
            // 9. wordx_export pages with existing file in out_dir
            json!({
                "jsonrpc": "2.0", "id": 9, "method": "tools/call",
                "params": {
                    "name": "wordx_export",
                    "arguments": { "file": &main_s, "action": "pages", "out_dir": &pages_dir_s }
                }
            }),
            // 10. wordx_export md with fresh output + existing file in extract_media
            json!({
                "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                "params": {
                    "name": "wordx_export",
                    "arguments": { "file": &main_s, "action": "md", "output": &fresh_md_s, "extract_media": &media_dir_s }
                }
            }),
            // 11. wordx_eq_xref sync_frontmatter check_only=true is still allowed under --no-overwrite
            json!({
                "jsonrpc": "2.0", "id": 11, "method": "tools/call",
                "params": {
                    "name": "wordx_eq_xref",
                    "arguments": { "action": "sync_frontmatter", "source": &main_s, "target": &target_s, "check_only": true }
                }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &no_ow_opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 11);
        for (i, r) in resps.iter().take(10).enumerate() {
            assert_eq!(
                r["result"]["isError"],
                true,
                "req {} should fail: {r}",
                i + 1
            );
            assert_eq!(
                r["result"]["structuredContent"]["code"],
                "PATH_DENIED",
                "req {} expected PATH_DENIED: {r}",
                i + 1
            );
        }
        assert_eq!(resps[10]["result"]["isError"], false, "{}", resps[10]);

        assert_eq!(fs::read(&cross_doc).unwrap(), cross_before);
        assert_eq!(fs::read(&target_doc).unwrap(), target_before);
        assert_eq!(fs::read(&target2_doc).unwrap(), target2_before);
        assert_eq!(fs::read(&existing_csl).unwrap(), csl_sentinel);
        assert_eq!(fs::read(&split_existing).unwrap(), b"SPLIT-SENTINEL");

        // Also check per-call overwrite=false when server no_overwrite=false for styles_install & batch split.
        let reqs_per_call = format!(
            "{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 20, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": {
                        "action": "styles_install",
                        "csl_file": &install_csl_s,
                        "styles_dir": &styles_s,
                        "overwrite": false
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 21, "method": "tools/call",
                "params": {
                    "name": "wordx_batch",
                    "arguments": {
                        "file": &main_s,
                        "output": &fresh3_s,
                        "overwrite": false,
                        "ops": [{ "op": "split", "out_dir": &split_dir_s }]
                    }
                }
            }),
        );
        let mut out2 = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs_per_call.as_bytes()),
            &mut out2,
            &sandbox,
            &McpOptions::default(),
            &cfg,
        )
        .unwrap();
        let resps2: Vec<Value> = String::from_utf8(out2)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps2.len(), 2);
        for r in &resps2 {
            assert_eq!(r["result"]["isError"], true, "{r}");
            assert_eq!(
                r["result"]["structuredContent"]["code"], "PATH_DENIED",
                "{r}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn v017_mcp_tool_count_and_schemas() {
        let defs = build_tool_definitions();
        assert_eq!(defs.len(), 50, "MCP tool ceiling must stay exactly 50");

        let find_tool = |name: &str| -> &Value {
            defs.iter()
                .find(|t| t["name"].as_str() == Some(name))
                .unwrap_or_else(|| panic!("missing tool {name}"))
        };

        let fmt_apply = find_tool("wordx_format_apply");
        let fmt_props = &fmt_apply["inputSchema"]["properties"];
        let targets = fmt_props["target"]["enum"].as_array().unwrap();
        assert!(targets.iter().any(|v| v == "compat"));
        assert!(targets.iter().any(|v| v == "math"));
        assert_eq!(fmt_props["section"]["type"], json!(["string", "integer"]));
        assert!(fmt_props.get("clear_tabs").is_some());
        assert!(fmt_props.get("upgrade").is_some());
        assert!(fmt_props.get("para").is_some());
        assert!(fmt_props.get("contains").is_some());
        assert!(fmt_props.get("gutter").is_some());
        assert!(fmt_props.get("mirror_margins").is_some());
        assert!(fmt_props.get("even_odd").is_some());

        let hf = find_tool("wordx_header_footer");
        assert!(hf["inputSchema"]["properties"].get("even_odd").is_some());

        let sanitize = find_tool("wordx_sanitize");
        assert!(
            sanitize["inputSchema"]["properties"]
                .get("strip_metadata")
                .is_some()
        );

        let math = find_tool("wordx_math_render");
        assert_eq!(math["inputSchema"]["required"], json!([]));
        let math_actions = math["inputSchema"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap();
        for a in ["list", "replace", "delete"] {
            assert!(
                math_actions.iter().any(|v| v == a),
                "missing math action {a}"
            );
        }

        let cite_edit = find_tool("wordx_cite_edit");
        assert!(
            cite_edit["inputSchema"]["properties"]["action"]["enum"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "remove")
        );
        assert!(
            cite_edit["inputSchema"]["properties"]
                .get("allow_delete")
                .is_some()
        );

        let split = find_tool("wordx_edit_insert_paragraph");
        assert!(
            split["inputSchema"]["properties"]["action"]["enum"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "split_para")
        );

        let fig = find_tool("wordx_figure_edit");
        for prop in [
            "name",
            "caption_style",
            "caption_font",
            "caption_font_ea",
            "caption_size",
            "caption_bold",
            "caption_italic",
            "caption_align",
        ] {
            assert!(
                fig["inputSchema"]["properties"].get(prop).is_some(),
                "missing figure prop {prop}"
            );
        }

        for scoped_tool in [
            "wordx_read",
            "wordx_search",
            "wordx_lint",
            "wordx_review_list",
            "wordx_format_inspect",
            "wordx_format_apply",
        ] {
            let props = &find_tool(scoped_tool)["inputSchema"]["properties"];
            for key in [
                "para",
                "section",
                "style",
                "contains",
                "body_only",
                "headings_only",
                "tables_only",
            ] {
                assert!(
                    props.get(key).is_some(),
                    "{scoped_tool} missing scope property {key}"
                );
            }
        }
    }

    #[test]
    fn v017_mcp_hashes_compat_sanitize_lint_and_scopes() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_v017_mcp_ops");
        let dir = _dir_guard.path().to_path_buf();
        let doc_path = dir.join("doc.docx");
        let doc_s = doc_path.display().to_string();

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/><Override PartName="/word/settings.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml"/><Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/></Types>"#,
        );
        pkg.set_part_string(
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/></Relationships>"#,
        );
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/></Relationships>"#,
        );
        pkg.set_part_string(
            "word/styles.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style><w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style></w:styles>"#,
        );
        pkg.set_part_string(
            "word/settings.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word/2013/wordml" w:val="12"/></w:compat></w:settings>"#,
        );
        pkg.set_part_string(
            "docProps/core.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:creator>Author Alpha</dc:creator></cp:coreProperties>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p w:rsidR="00112233"><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Methods</w:t></w:r></w:p><w:p w:rsidR="00112233"><w:pPr><w:tabs><w:tab w:val="left" w:pos="720"/></w:tabs></w:pPr><w:r><w:t>Tabbed text.</w:t></w:r><m:oMath><m:r><m:rPr><m:sty m:val="i"/></m:rPr><m:t>x-1</m:t></m:r></m:oMath></w:p><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Results</w:t></w:r></w:p><w:p><w:r><w:t>Other section ok.</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#,
        );
        pkg.save_atomic(
            &doc_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let created_path = dir.join("created.docx");
        let created_s = created_path.display().to_string();
        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let ro_sandbox = McpSandbox::new(std::slice::from_ref(&dir), true).unwrap();
        let cfg = WordxConfig::default();

        // Read-only server must allow target=compat inspect without upgrade
        let ro_req = format!(
            "{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &doc_s, "target": "compat" } }
            })
        );
        let mut ro_out = Vec::new();
        run_mcp_server(
            Cursor::new(ro_req.as_bytes()),
            &mut ro_out,
            &ro_sandbox,
            &cfg,
        )
        .unwrap();
        let ro_resp: Value = serde_json::from_slice(&ro_out).unwrap();
        assert_eq!(ro_resp["result"]["isError"], false, "{ro_resp}");
        let ro_payload: Value =
            serde_json::from_str(ro_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(ro_payload["mode_before"], 12);
        assert_eq!(ro_payload["mode_after"], 12);

        let initial_sha = sha256_file_hex(&doc_path).unwrap();
        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
            // 1. wordx_new emits sha256_before=null + sha256_after
            json!({
                "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                "params": { "name": "wordx_new", "arguments": { "file": &created_s, "preset": "blank" } }
            }),
            // 2. compat upgrade 15 mutates + emits sha256_before/after
            json!({
                "jsonrpc": "2.0", "id": 11, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &doc_s, "target": "compat", "upgrade": 15 } }
            }),
            // 3. sanitize strip_rsids with strip_metadata=false preserves core.xml (and maintenance-only fix_docpr_ids also preserves metadata by default)
            json!({
                "jsonrpc": "2.0", "id": 12, "method": "tools/call",
                "params": { "name": "wordx_sanitize", "arguments": { "file": &doc_s, "strip_rsids": true, "fix_docpr_ids": true, "strip_metadata": false } }
            }),
            // 4. format para clear_tabs with section="Methods" string
            json!({
                "jsonrpc": "2.0", "id": 13, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &doc_s, "target": "para", "section": "Methods", "clear_tabs": true } }
            }),
            // 5. format math scoped to para=["p1"] with fix_minus=true
            json!({
                "jsonrpc": "2.0", "id": 14, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &doc_s, "target": "math", "para": ["p1"], "fix_minus": true } }
            }),
            // 6. wordx_lint scoped by section returns items + profile + summary
            json!({
                "jsonrpc": "2.0", "id": 15, "method": "tools/call",
                "params": { "name": "wordx_lint", "arguments": { "file": &doc_s, "profile": "academic", "section": "Methods" } }
            }),
            // 7. format page with string section must error cleanly
            json!({
                "jsonrpc": "2.0", "id": 16, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &doc_s, "target": "page", "section": "Methods", "paper": "a4" } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server(Cursor::new(reqs.as_bytes()), &mut out, &sandbox, &cfg).unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 7);

        let parse_payload = |idx: usize| -> Value {
            assert_eq!(
                resps[idx]["result"]["isError"], false,
                "resp[{idx}]: {}",
                resps[idx]
            );
            serde_json::from_str(resps[idx]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap()
        };

        let p0 = parse_payload(0);
        assert!(p0["sha256_before"].is_null());
        assert_eq!(
            p0["sha256_after"].as_str().unwrap(),
            sha256_file_hex(&created_path).unwrap()
        );

        let p1 = parse_payload(1);
        assert_eq!(p1["mode_after"], 15);
        assert_eq!(p1["sha256_before"], initial_sha);
        assert!(p1["sha256_after"].as_str().is_some());

        let p2 = parse_payload(2);
        assert!(p2["report"]["rsids_removed"].as_u64().unwrap() > 0);
        assert_eq!(
            p2["report"]["core_fields_cleared"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        assert!(p2["sha256_before"].as_str().is_some());
        assert!(p2["sha256_after"].as_str().is_some());

        let p3 = parse_payload(3);
        assert!(p3["report"]["items_updated"].as_u64().unwrap() >= 1);
        assert!(p3["sha256_after"].as_str().is_some());

        let p4 = parse_payload(4);
        assert_eq!(p4["patched_paras"], json!([1]));
        assert!(p4["sha256_after"].as_str().is_some());

        let p5 = parse_payload(5);
        assert!(p5["items"].is_array());
        assert_eq!(p5["profile"], "academic");
        assert!(p5["summary"]["total"].is_u64());

        assert_eq!(resps[6]["result"]["isError"], true, "{}", resps[6]);

        let final_pkg = DocxPackage::open(&doc_path).unwrap();
        let core_xml = final_pkg.read_part_string("docProps/core.xml").unwrap();
        assert!(core_xml.contains("Author Alpha"));
        let doc_xml = final_pkg.read_part_string("word/document.xml").unwrap();
        assert!(!doc_xml.contains("<w:tabs>"));
        assert!(doc_xml.contains("x\u{2212}1"));
    }

    #[test]
    fn v017_mcp_math_split_cite_remove_and_figure_insert() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_v017_mcp_edit");
        let dir = _dir_guard.path().to_path_buf();
        let doc_path = dir.join("work.docx");
        let img_path = dir.join("tiny.png");
        let doc_s = doc_path.display().to_string();
        let img_s = img_path.display().to_string();

        fs::write(
            &img_path,
            [
                0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
                0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
                0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
                0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
                0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
            ],
        )
        .unwrap();

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/></Types>"#,
        );
        pkg.set_part_string(
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
        );
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#,
        );
        pkg.set_part_string(
            "word/styles.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style><w:style w:type="paragraph" w:styleId="Caption"><w:name w:val="Caption"/></w:style></w:styles>"#,
        );
        let cite_json = r#"ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"cid001","citationItems":[{"id":1,"uris":["http://zotero.org/users/1/items/KEYA1111"],"itemData":{"id":1,"type":"article-journal","title":"Paper A","author":[{"family":"Smith"}],"issued":{"date-parts":[[2024]]}}}],"schema":"https://github.com/citation-style-language/schema/raw/master/csl-citation.json"}"#;
        let doc_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:t>First sentence. Second sentence.</w:t></w:r></w:p><w:p><w:r><w:t>Claim text </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> {cite_json} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>[1]</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t>.</w:t></w:r></w:p><w:p><w:r><w:t>Eq line: </w:t></w:r><m:oMath><m:r><m:t>a+b</m:t></m:r></m:oMath></w:p><w:sectPr/></w:body></w:document>"#
        );
        pkg.set_part_string("word/document.xml", &doc_xml);
        pkg.save_atomic(
            &doc_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
            // 1. #315 render $$a/b$$ -> auto display, strips $$, linear / warning doesn't block
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_math_render", "arguments": { "latex": "$$a/b$$" } }
            }),
            // 2. #317 split_para after "First sentence."
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_edit_insert_paragraph", "arguments": { "file": &doc_s, "action": "split_para", "para": "p0", "after": "First sentence." } }
            }),
            // 3. #317 math list
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_math_render", "arguments": { "file": &doc_s, "action": "list" } }
            }),
            // 4. #317 math replace at index 0
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_math_render", "arguments": { "file": &doc_s, "action": "replace", "index": 0, "new_latex": "$c+d$" } }
            }),
            // 5. #317 math delete at index 0
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_math_render", "arguments": { "file": &doc_s, "action": "delete", "index": 0 } }
            }),
            // 6. #317 cite remove field 0
            json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": { "name": "wordx_cite_edit", "arguments": { "file": &doc_s, "action": "remove", "fields": ["0"] } }
            }),
            // 7. #318 figure insert with caption styling & name "PlotAlpha"
            json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": { "name": "wordx_figure_edit", "arguments": { "file": &doc_s, "action": "insert", "image": &img_s, "para": "p0", "caption": "Figure 1: Alpha.", "caption_style": "Caption", "caption_font": "Arial", "caption_size": "10pt", "caption_bold": true, "caption_align": "left", "align": "center", "name": "PlotAlpha" } }
            }),
            // 8. #318 second insert with same name -> deduplicated to PlotAlpha_2
            json!({
                "jsonrpc": "2.0", "id": 8, "method": "tools/call",
                "params": { "name": "wordx_figure_edit", "arguments": { "file": &doc_s, "action": "insert", "image": &img_s, "para": "p0", "name": "PlotAlpha" } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server(Cursor::new(reqs.as_bytes()), &mut out, &sandbox, &cfg).unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 8);
        for (idx, r) in resps.iter().enumerate() {
            assert_eq!(r["result"]["isError"], false, "resp[{idx}]: {r}");
        }

        let math_omml = resps[0]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(math_omml.contains("<m:oMathPara>"));
        assert!(!math_omml.contains('$'));

        let parse_json = |idx: usize| -> Value {
            serde_json::from_str(resps[idx]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap()
        };
        let split_rep = parse_json(1);
        assert!(split_rep["sha256_after"].as_str().is_some());

        let list_rep = parse_json(2);
        assert_eq!(list_rep.as_array().unwrap().len(), 1);

        let rep_rep = parse_json(3);
        assert!(rep_rep["sha256_after"].as_str().is_some());

        let del_rep = parse_json(4);
        assert!(del_rep["sha256_after"].as_str().is_some());

        let cite_rep = parse_json(5);
        assert!(cite_rep["sha256_after"].as_str().is_some());

        let fig1_rep = parse_json(6);
        assert!(fig1_rep["sha256_after"].as_str().is_some());
        let fig2_rep = parse_json(7);
        assert!(fig2_rep["sha256_after"].as_str().is_some());

        let final_pkg = DocxPackage::open(&doc_path).unwrap();
        let final_xml = final_pkg.read_part_string("word/document.xml").unwrap();
        assert!(!final_xml.contains("ZOTERO_ITEM"));
        assert!(!final_xml.contains("<m:oMath"));
        assert!(final_xml.contains("PlotAlpha"));
        assert!(final_xml.contains("PlotAlpha_2"));
        assert!(final_xml.contains("Arial"));
    }

    #[test]
    fn mcp_cite_sync_preview_supports_csl_and_styles_dir_keeping_50_tools() {
        let defs = tool_definitions();
        assert_eq!(defs.len(), 50, "MCP tool ceiling must stay exactly 50");

        let _dir_guard = crate::config::TempDirGuard::create_unique("mcp_csl_102");
        let dir = _dir_guard.path().to_path_buf();
        let styles_dir = dir.join("styles");
        fs::create_dir_all(&styles_dir).unwrap();
        let csl_path = styles_dir.join("custom-mcp.csl");
        fs::write(
            &csl_path,
            r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>Custom MCP Style</title>
    <id>http://www.zotero.org/styles/custom-mcp</id>
    <category citation-format="numeric"/>
  </info>
  <citation>
    <layout prefix="{{" suffix="}}" delimiter=",">
      <text variable="citation-number"/>
    </layout>
  </citation>
  <bibliography>
    <layout suffix=".">
      <text variable="citation-number" prefix="{{" suffix="}} "/>
      <text variable="title"/>
    </layout>
  </bibliography>
</style>"#,
        )
        .unwrap();

        let doc_path = dir.join("paper.docx");
        let e1 = wordx_cite::BibEntry {
            key: "K1".to_string(),
            uri: "http://zotero.org/users/1/items/K1".to_string(),
            title: "Atmospheric Overturning".to_string(),
            first_author: "Smith".to_string(),
            year: "2024".to_string(),
            csl_json: json!({
                "id": "K1",
                "type": "article-journal",
                "title": "Atmospheric Overturning",
                "author": [{ "family": "Smith", "given": "Alice" }],
                "issued": { "date-parts": [[2024]] }
            }),
        };
        let f1 = wordx_cite::ZoteroLiveBuilder::build_field_xml("cid1", &[e1], "?", false).unwrap();
        let bibl = wordx_cite::build_zotero_bib_field_xml(&wordx_span::RunStyle::default());
        wordx_pkg::create_new_docx(
            &doc_path,
            &wordx_pkg::NewDocOptions {
                preset: wordx_pkg::NewDocPreset::Blank,
                paper: wordx_pkg::PaperPreset::A4,
                title: None,
                author: None,
                force: true,
            },
        )
        .unwrap();
        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            &format!(
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                    r#"<w:p><w:r><w:t>Test</w:t></w:r>{f1}<w:r><w:t>.</w:t></w:r></w:p>"#,
                    r#"<w:p>{bibl}</w:p>"#,
                    r#"<w:sectPr/></w:body></w:document>"#,
                ),
                f1 = f1,
                bibl = bibl,
            ),
        );
        pkg.save_atomic(
            &doc_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let doc_s = doc_path.display().to_string();
        let sd_s = styles_dir.display().to_string();
        let reqs = format!(
            "{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": {
                        "action": "sync",
                        "file": &doc_s,
                        "csl": "custom-mcp",
                        "styles_dir": &sd_s,
                        "with_bib": true
                    }
                }
            }),
        );
        let mut out = Vec::new();
        run_mcp_server(Cursor::new(reqs.as_bytes()), &mut out, &sandbox, &cfg).unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);
        assert_eq!(resps[1]["result"]["isError"], false, "{}", resps[1]);
        let body: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(body["report"]["engine"], "csl-1.0.2");
        assert_eq!(body["report"]["changes"][0]["after"], "{{1}}");
        assert_eq!(body["report"]["bib_entries_updated"], 1);
    }

    #[test]
    fn mcp_edit_replace_text_across_omath_and_zotero_field_barriers_passes_lint() {
        let _dir_guard =
            crate::config::TempDirGuard::create_unique("wordx_mcp_barrier_replace_333");
        let dir = _dir_guard.path().to_path_buf();
        let doc_path = dir.join("barrier.docx");

        wordx_pkg::create_new_docx(
            &doc_path,
            &wordx_pkg::NewDocOptions {
                preset: wordx_pkg::NewDocPreset::Blank,
                paper: wordx_pkg::PaperPreset::A4,
                title: None,
                author: None,
                force: true,
            },
        )
        .unwrap();

        let math_xml =
            r#"<m:oMath><m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>ψ</m:t></m:r></m:oMath>"#;
        let zot_xml = concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c333","citationItems":[{"id":1}]} </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>(Smith, 2024)</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        );
        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            &format!(
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
                    r#"<w:p><w:r><w:t xml:space="preserve">The metric </w:t></w:r>{math_xml}<w:r><w:t xml:space="preserve"> scales as shown in </w:t></w:r>{zot_xml}<w:r><w:t>.</w:t></w:r></w:p>"#,
                    r#"<w:sectPr/></w:body></w:document>"#,
                ),
                math_xml = math_xml,
                zot_xml = zot_xml,
            ),
        );
        pkg.save_atomic(
            &doc_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let doc_s = doc_path.display().to_string();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_edit_replace_text",
                    "arguments": {
                        "file": &doc_s,
                        "para": "p0",
                        "old": "The metric ψ scales as shown in (Smith, 2024).",
                        "new": "The normalized metric ψ varies as reported in (Smith, 2024).",
                        "track": true,
                        "word_diff": true,
                        "author": "Reviewer"
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_edit_replace_text",
                    "arguments": {
                        "file": &doc_s,
                        "para": "p0",
                        "old": "{{FIELD}}.",
                        "new": "{{FIELD}} cleanly!",
                        "track": false
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {
                    "name": "wordx_lint",
                    "arguments": {
                        "file": &doc_s,
                        "profile": "academic"
                    }
                }
            }),
        );
        let mut out = Vec::new();
        run_mcp_server(Cursor::new(reqs.as_bytes()), &mut out, &sandbox, &cfg).unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);
        assert_eq!(resps[0]["result"]["tools"].as_array().unwrap().len(), 50);
        assert_eq!(resps[1]["result"]["isError"], false, "{}", resps[1]);
        assert_eq!(resps[2]["result"]["isError"], false, "{}", resps[2]);
        assert_eq!(resps[3]["result"]["isError"], false, "{}", resps[3]);

        let lint_txt = resps[3]["result"]["content"][0]["text"].as_str().unwrap();
        let lint_val: Value = serde_json::from_str(lint_txt).unwrap();
        let w007_issues: Vec<&Value> = lint_val["issues"]
            .as_array()
            .map(|arr| arr.iter().filter(|it| it["code"] == "W007").collect())
            .unwrap_or_default();
        assert!(
            w007_issues.is_empty(),
            "unexpected W007 issues: {w007_issues:?}"
        );

        let final_pkg = DocxPackage::open(&doc_path).unwrap();
        let final_xml = final_pkg.read_part_string("word/document.xml").unwrap();
        assert!(final_xml.contains(math_xml));
        assert!(final_xml.contains(zot_xml));
        assert!(final_xml.contains("cleanly!"));
        let final_idx = DocumentIndex::parse(&final_xml).unwrap();
        assert_eq!(final_idx.math_spans.len(), 1);
        assert!(!final_idx.math_spans[0].wrapped_in_revision);
        assert_eq!(final_idx.fields.len(), 1);
        assert!(!final_idx.fields[0].in_revision);
    }

    #[test]
    fn mcp_dry_run_output_sandbox_blocks_oracle_and_unc_across_all_paths() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_dryrun_sandbox");
        let dir = _dir_guard.path().to_path_buf();
        let _outside_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_dryrun_outside");
        let outside_dir = _outside_guard.path().to_path_buf();

        let doc_path = dir.join("inside.docx");
        crate::commands::apply_new(
            &doc_path,
            "blank",
            "a4",
            Some("Sandbox"),
            Some("Tester"),
            false,
        )
        .unwrap();
        let outside_existing = outside_dir.join("secret.docx");
        fs::write(&outside_existing, b"outside secret payload").unwrap();
        let outside_missing = outside_dir.join("missing.docx");
        let outside_missing_dir = outside_dir.join("missing_sub").join("probe.docx");

        let doc_s = doc_path.display().to_string();
        let inside_new_s = dir.join("preview_new.docx").display().to_string();
        let outside_existing_s = outside_existing.display().to_string();
        let outside_missing_s = outside_missing.display().to_string();
        let outside_missing_dir_s = outside_missing_dir.display().to_string();
        let unc_s = r"\\server\share\probe.docx";
        let dummy_sha = "0".repeat(64);

        let ro_sandbox = McpSandbox::new(std::slice::from_ref(&dir), true).unwrap();
        let rw_sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();

        // All 5 dry-run bypass paths + compat inspect must reject outside existing/missing/UNC paths
        // and never leak sha256_before or CONFLICT_SHA256.
        let blocked_calls = [
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "wordx_format_apply",
                    "arguments": {
                        "file": &doc_s,
                        "target": "harden_bib_style",
                        "dry_run": true,
                        "output": &outside_existing_s,
                        "if_match": &dummy_sha
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_format_apply",
                    "arguments": {
                        "file": &doc_s,
                        "target": "compat",
                        "output": unc_s
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_edit",
                    "arguments": {
                        "file": &doc_s,
                        "action": "relink",
                        "dry_run": true,
                        "output": &outside_existing_s
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_edit",
                    "arguments": {
                        "file": &doc_s,
                        "action": "repair",
                        "dry_run": true,
                        "output": &outside_missing_dir_s
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": {
                        "file": &doc_s,
                        "action": "sync_itemdata",
                        "detach_stale_uris": true,
                        "dry_run": true,
                        "output": &outside_missing_s
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": {
                        "file": &doc_s,
                        "action": "repair",
                        "dry_run": true,
                        "output": unc_s
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": {
                        "file": &doc_s,
                        "action": "relink",
                        "dry_run": true,
                        "output": &outside_existing_s,
                        "if_match": &dummy_sha
                    }
                }
            }),
        ];

        for sandbox in [&ro_sandbox, &rw_sandbox] {
            let mut batch_req = String::new();
            for c in &blocked_calls {
                batch_req.push_str(&c.to_string());
                batch_req.push('\n');
            }
            let mut out = Vec::new();
            run_mcp_server(Cursor::new(batch_req.as_bytes()), &mut out, sandbox, &cfg).unwrap();
            let resps: Vec<Value> = String::from_utf8(out)
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            assert_eq!(resps.len(), blocked_calls.len());
            for (idx, resp) in resps.iter().enumerate() {
                assert_eq!(resp["result"]["isError"], true, "call {idx}: {resp}");
                let txt = resp["result"]["content"][0]["text"].as_str().unwrap();
                assert!(
                    !txt.contains("CONFLICT_SHA256"),
                    "call {idx} leaked if_match oracle: {txt}"
                );
                assert!(
                    txt.contains("outside allowed MCP sandbox")
                        || txt.contains("Windows UNC or device path"),
                    "call {idx} unexpected error: {txt}"
                );
            }
        }

        // Valid dry-run calls in --read-only mode (both omitted output and in-sandbox output) must succeed.
        let allowed_calls = format!(
            "{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                "params": {
                    "name": "wordx_format_apply",
                    "arguments": { "file": &doc_s, "target": "harden_bib_style", "dry_run": true }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 11, "method": "tools/call",
                "params": {
                    "name": "wordx_format_apply",
                    "arguments": { "file": &doc_s, "target": "harden_bib_style", "dry_run": true, "output": &inside_new_s }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 12, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_sync_preview",
                    "arguments": { "file": &doc_s, "action": "sync_itemdata", "detach_stale_uris": true, "dry_run": true, "output": &inside_new_s }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 13, "method": "tools/call",
                "params": {
                    "name": "wordx_cite_edit",
                    "arguments": { "file": &doc_s, "action": "repair", "dry_run": true, "output": &doc_s }
                }
            }),
        );
        let mut ok_out = Vec::new();
        run_mcp_server(
            Cursor::new(allowed_calls.as_bytes()),
            &mut ok_out,
            &ro_sandbox,
            &cfg,
        )
        .unwrap();
        let ok_resps: Vec<Value> = String::from_utf8(ok_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(ok_resps.len(), 4);
        for (idx, resp) in ok_resps.iter().enumerate() {
            assert_eq!(resp["result"]["isError"], false, "allowed {idx}: {resp}");
        }
        assert_eq!(tool_definitions().len(), 50);

        let _ = fs::remove_file(&outside_existing);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn issue_346_mcp_replace_text_and_batch_vert_align_warnings_and_preserve() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_346");
        let dir = _dir_guard.path().to_path_buf();
        let doc_path = dir.join("units.docx");
        let out_pres = dir.join("units_pres.docx");
        let out_batch = dir.join("units_batch.docx");
        apply_new(&doc_path, "blank", "a4", Some("Units 346"), None, true).unwrap();

        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:r><w:t xml:space="preserve">Flux reaches 300 W m</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−2</w:t></w:r></w:p>"#,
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

        assert_eq!(tool_definitions().len(), 50);
        let tools_def = tool_definitions();
        let rep_tool = tools_def
            .iter()
            .find(|t| t["name"] == "wordx_edit_replace_text")
            .unwrap();
        assert!(
            rep_tool["inputSchema"]["properties"]
                .get("preserve_vert_align")
                .is_some(),
            "wordx_edit_replace_text schema must expose preserve_vert_align"
        );

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let doc_s = doc_path.display().to_string();
        let pres_s = out_pres.display().to_string();
        let batch_s = out_batch.display().to_string();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "wordx_edit_replace_text",
                    "arguments": {
                        "file": &doc_s,
                        "para": "p0",
                        "old": "Flux reaches 300 W m−2",
                        "new": "Flux exceeds 300 W m−2",
                        "plain": true,
                        "dry_run": true
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {
                    "name": "wordx_edit_replace_text",
                    "arguments": {
                        "file": &doc_s,
                        "output": &pres_s,
                        "para": "p0",
                        "old": "Flux reaches 300 W m−2",
                        "new": "Flux exceeds 300 W m−2",
                        "plain": true,
                        "track": true,
                        "preserve_vert_align": true
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "wordx_batch",
                    "arguments": {
                        "file": &doc_s,
                        "dry_run": true,
                        "ops": [{
                            "op": "replace_text",
                            "para": "p0",
                            "old": "Flux reaches 300 W m−2",
                            "new": "Flux exceeds 300 W m−2",
                            "plain": true
                        }]
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {
                    "name": "wordx_batch",
                    "arguments": {
                        "file": &doc_s,
                        "output": &batch_s,
                        "ops": [{
                            "op": "replace_text",
                            "para": "p0",
                            "old": "Flux reaches 300 W m−2",
                            "new": "Flux exceeds 300 W m−2",
                            "plain": true,
                            "preserve_vert_align": true
                        }]
                    }
                }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server(Cursor::new(reqs.as_bytes()), &mut out, &sandbox, &cfg).unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 4);
        for (idx, resp) in resps.iter().enumerate() {
            assert_eq!(resp["result"]["isError"], false, "call {idx}: {resp}");
        }

        // Call 1: dry_run plain replace_text emits structured warning in report.warnings.
        let r1: Value =
            serde_json::from_str(resps[0]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r1["report"]["warnings"].as_array().unwrap().len(), 1);
        assert_eq!(
            r1["report"]["warnings"][0]["code"].as_str(),
            Some("VERT_ALIGN_FLATTENED")
        );
        assert_eq!(r1["report"]["warnings"][0]["old_vert_align_runs"], 1);
        assert_eq!(r1["report"]["warnings"][0]["new_vert_align_runs"], 0);

        // Call 2: preserve_vert_align=true produces no warnings and preserves superscript XML.
        let r2: Value =
            serde_json::from_str(resps[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert!(r2["report"].get("warnings").is_none());
        let pkg2 = DocxPackage::open(&out_pres).unwrap();
        let xml2 = pkg2.read_part_string("word/document.xml").unwrap();
        assert!(xml2.contains(r#"<w:vertAlign w:val="superscript"/>"#));
        assert!(!xml2.contains("<w:delText>−2</w:delText>"));

        // Call 3: wordx_batch dry_run plain replace_text surfaces warning in summary.warnings.
        let r3: Value =
            serde_json::from_str(resps[2]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(r3["warnings"].as_array().unwrap().len(), 1);
        assert_eq!(
            r3["warnings"][0]["code"].as_str(),
            Some("VERT_ALIGN_FLATTENED")
        );

        // Call 4: wordx_batch with preserve_vert_align=true emits no warnings and preserves superscript.
        let r4: Value =
            serde_json::from_str(resps[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert!(r4.get("warnings").is_none());
        let pkg4 = DocxPackage::open(&out_batch).unwrap();
        let xml4 = pkg4.read_part_string("word/document.xml").unwrap();
        assert!(xml4.contains(r#"<w:vertAlign w:val="superscript"/>"#));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn issue_353_mcp_even_odd_gutter_mirror_margins_and_inspect_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_mcp_353_test");
        let dir = _dir_guard.path().to_path_buf();
        let docx_path = dir.join("layout353.docx");
        apply_new(&docx_path, "blank", "a4", Some("Layout353"), None, false).unwrap();

        let mut pkg = DocxPackage::open(&docx_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:r><w:t>Sec 0 intro.</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1304" w:bottom="1440" w:left="1304" w:gutter="284"/></w:sectPr></w:pPr></w:p>"#,
                r#"<w:p><w:r><w:t>Sec 1 body.</w:t></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:gutter="0"/></w:sectPr>"#,
                r#"</w:body></w:document>"#
            ),
        );
        pkg.save_atomic(
            &docx_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sandbox = McpSandbox::new(std::slice::from_ref(&dir), false).unwrap();
        let cfg = WordxConfig::default();
        let opts = McpOptions::default();
        let p_s = docx_path.display().to_string();

        let reqs = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
            serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "page", "section": 1, "gutter": "400tw", "mirror_margins": true, "even_odd": true } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "wordx_format_inspect", "arguments": { "file": &p_s, "action": "sections" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "wordx_format_inspect", "arguments": { "file": &p_s, "action": "inspect" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "wordx_header_footer", "arguments": { "file": &p_s, "action": "set", "slot": "footer", "section": 0, "kind": "default", "page_num": true, "even_odd": false } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "page_num", "section": 1, "format": "decimal", "even_odd": true } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": { "name": "wordx_format_apply", "arguments": { "file": &p_s, "target": "page", "mirror_margins": false } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": { "name": "wordx_validate", "arguments": { "file": &p_s } }
            }),
        );

        let mut out = Vec::new();
        run_mcp_server_with_opts(
            Cursor::new(reqs.as_bytes()),
            &mut out,
            &sandbox,
            &opts,
            &cfg,
        )
        .unwrap();
        let resps: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(resps.len(), 7);
        for resp in &resps {
            assert_eq!(resp["result"]["isError"], false, "unexpected error: {resp}");
        }

        let parse_body = |idx: usize| -> Value {
            serde_json::from_str(resps[idx]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap()
        };

        let r1 = parse_body(0);
        assert_eq!(r1["mirror_margins"], true);
        assert_eq!(r1["even_and_odd_headers"], true);

        let secs = parse_body(1);
        let arr = secs.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["margins"]["gutter"], 284);
        assert_eq!(arr[1]["margins"]["gutter"], 400);
        assert_eq!(arr[0]["mirror_margins"], true);
        assert_eq!(arr[0]["even_and_odd_headers"], true);

        let insp = parse_body(2);
        assert_eq!(insp["page_layout"]["margin_gutter_twips"], 400);
        assert_eq!(insp["mirror_margins"], true);
        assert_eq!(insp["even_and_odd_headers"], true);
        assert_eq!(insp["sections"][0]["margins"]["gutter"], 284);
        assert_eq!(insp["sections"][1]["margins"]["gutter"], 400);

        let r4 = parse_body(3);
        assert_eq!(r4["even_and_odd_enabled"], false);

        let r5 = parse_body(4);
        assert_eq!(r5["even_and_odd_headers"], true);

        let r6 = parse_body(5);
        assert_eq!(r6["mirror_margins"], false);
        assert_eq!(r6["even_and_odd_headers"], true);

        let val = parse_body(6);
        assert_eq!(val["ok"], true);

        let _ = fs::remove_dir_all(&dir);
    }
}
