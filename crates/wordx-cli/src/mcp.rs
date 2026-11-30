use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wordx_cite::{ZoteroSqliteBackend, detect_citations, unlink_citations};
use wordx_omml::{compile_latex_to_omml, lint_omml};
use wordx_pkg::DocxPackage;
use wordx_review::{
    AlignKind, EditOptions, FormatPreset, IndentSpec, LineNumberMode, LineSpacingSpec,
    LintProfile, NoteKind, OrientationKind, PageLayoutSpec, PaperKind, ParaFormatSpec,
    ParaSelector, RichMode, TextFormatSpec, accept_all_revisions, edit_delete_paragraph,
    edit_insert_paragraph, edit_replace_text, format_page, format_para, format_preset,
    format_text, inspect_formatting, lint_document, list_figures, list_hyperlinks, list_notes,
    list_revisions, list_xrefs, normalize_color, parse_comments_with_anchors, parse_font_size_pt,
    parse_length_twips, table_append_row, table_set_cell, toggle_checkbox,
};
use wordx_span::{DocumentIndex, parse_table_structure};

use crate::batch::{BatchOp, BatchScript, execute_batch_script};
use crate::cite_cmds::{apply_cite_inject, parse_citation_mode, search_citations_data};
use crate::commands::{
    CommitOptions, ReadView, build_inspect_report, build_validate_report, commit_package,
    parse_range, parse_unlink_scope, render_paragraph_compact, resolve_part_path,
    strip_comments_from_package,
};
use crate::config::WordxConfig;
use crate::doc_cmds::{
    apply_export_pages, apply_export_pdf, apply_footnote_add, apply_footnote_delete,
    apply_link_add, apply_sanitize, build_link_check_report, inspect_package_metadata,
};
use crate::edit_cmds::apply_comments_add;
use crate::figure_cmds::{
    apply_figure_insert, apply_figure_link, apply_figure_renumber, apply_figure_reorder,
    apply_figure_replace, apply_figure_sync, apply_xref_sync, parse_renumber_rule,
};
use crate::format_cmds::build_para_scope;
use crate::review_cmds::{
    apply_comments_resolve, apply_diff, apply_review_accept, apply_review_reject,
};
use crate::table_cmds::{
    apply_eq_link, apply_eq_sync, apply_table_delete_row, apply_table_insert_row, apply_table_link,
    apply_table_reorder, apply_table_style, apply_table_sync,
};

/// Path sandbox and read-only policy enforced on every MCP tool invocation.
#[derive(Debug, Clone)]
pub struct McpSandbox {
    allowed_roots: Vec<PathBuf>,
    read_only: bool,
}

impl McpSandbox {
    pub fn new(allow_dirs: &[PathBuf], read_only: bool) -> Result<Self, String> {
        let roots_raw: Vec<PathBuf> = if allow_dirs.is_empty() {
            vec![
                std::env::current_dir()
                    .map_err(|e| format!("failed resolving current directory for MCP sandbox: {e}"))?,
            ]
        } else {
            allow_dirs.to_vec()
        };

        let mut allowed_roots = Vec::with_capacity(roots_raw.len());
        for raw in roots_raw {
            let canon = fs::canonicalize(&raw).map_err(|e| {
                format!(
                    "invalid --allow-dir '{}': {e}",
                    raw.display()
                )
            })?;
            allowed_roots.push(canon);
        }

        Ok(Self {
            allowed_roots,
            read_only,
        })
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn check_read_path(&self, raw: &Path) -> Result<PathBuf, String> {
        let canon = fs::canonicalize(raw)
            .map_err(|e| format!("cannot access '{}': {e}", raw.display()))?;
        if self.allowed_roots.iter().any(|root| canon.starts_with(root)) {
            Ok(canon)
        } else {
            Err(format!(
                "access denied: '{}' is outside allowed MCP sandbox directory",
                raw.display()
            ))
        }
    }

    pub fn check_write_path(&self, raw: &Path) -> Result<PathBuf, String> {
        if self.read_only {
            return Err(
                "MCP server is running in --read-only mode; write tools are disabled".to_string(),
            );
        }
        if raw.exists() {
            return self.check_read_path(raw);
        }
        if raw
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(format!(
                "access denied: parent '..' traversal not allowed for new target '{}'",
                raw.display()
            ));
        }
        let file_name = raw
            .file_name()
            .ok_or_else(|| format!("invalid output path '{}'", raw.display()))?;
        let parent = raw.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let canon_parent = fs::canonicalize(parent).map_err(|e| {
            format!(
                "cannot resolve parent directory of '{}': {e}",
                raw.display()
            )
        })?;
        let candidate = canon_parent.join(file_name);
        if self.allowed_roots.iter().any(|root| candidate.starts_with(root)) {
            Ok(candidate)
        } else {
            Err(format!(
                "access denied: '{}' is outside allowed MCP sandbox directory",
                raw.display()
            ))
        }
    }
}

pub fn cmd_mcp(allow_dirs: &[PathBuf], read_only: bool, cfg: &WordxConfig) -> Result<(), String> {
    let sandbox = McpSandbox::new(allow_dirs, read_only)?;
    eprintln!(
        "[wordx mcp] ready (read_only={}, roots={})",
        sandbox.is_read_only(),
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
    run_mcp_server(reader, writer, &sandbox, cfg)
}

#[derive(Debug, Deserialize)]
struct JsonRpcReq {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

/// Executes the synchronous JSON-RPC 2.0 MCP server loop over arbitrary buffered streams.
/// Supports standard newline-delimited JSON messages and Content-Length framed messages.
pub fn run_mcp_server<R: BufRead, W: Write>(
    mut reader: R,
    mut writer: W,
    sandbox: &McpSandbox,
    cfg: &WordxConfig,
) -> Result<(), String> {
    loop {
        let Some(raw_msg) = read_next_mcp_message(&mut reader)? else {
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
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": tool_definitions()
                }
            }),
            "tools/call" => {
                let name = req
                    .params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let args = req
                    .params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));

                match dispatch_tool(name, &args, sandbox, cfg) {
                    Ok(val) => {
                        let text = serde_json::to_string_pretty(&val)
                            .unwrap_or_else(|_| val.to_string());
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{ "type": "text", "text": text }],
                                "isError": false
                            }
                        })
                    }
                    Err(err_msg) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": err_msg }],
                            "isError": true
                        }
                    }),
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

fn read_next_mcp_message<R: BufRead>(reader: &mut R) -> Result<Option<String>, String> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("MCP stdin read error: {e}"))?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(len_val) = trimmed
            .strip_prefix("Content-Length:")
            .or_else(|| trimmed.strip_prefix("content-length:"))
        {
            let content_len = len_val
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("invalid Content-Length header: {trimmed}"))?;
            // Drain remaining headers until blank line
            loop {
                line.clear();
                let hn = reader
                    .read_line(&mut line)
                    .map_err(|e| format!("MCP header read error: {e}"))?;
                if hn == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let mut buf = vec![0u8; content_len];
            reader
                .read_exact(&mut buf)
                .map_err(|e| format!("MCP body read error: {e}"))?;
            let msg = String::from_utf8(buf)
                .map_err(|e| format!("MCP UTF-8 body error: {e}"))?;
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

fn opt_usize(args: &Value, field: &str) -> Option<usize> {
    args.get(field)
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
}

fn parse_view(raw: Option<&str>) -> Result<ReadView, String> {
    match raw.unwrap_or("final").to_ascii_lowercase().as_str() {
        "final" => Ok(ReadView::Final),
        "original" => Ok(ReadView::Original),
        "markup" => Ok(ReadView::Markup),
        other => Err(format!("unknown view '{other}' (expected final|original|markup)")),
    }
}

fn dispatch_tool(
    name: &str,
    args: &Value,
    sandbox: &McpSandbox,
    cfg: &WordxConfig,
) -> Result<Value, String> {
    match name {
        "wordx_inspect" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let rep = build_inspect_report(&file)?;
            serde_json::to_value(rep).map_err(|e| e.to_string())
        }
        "wordx_read" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let view = parse_view(opt_str(args, "view"))?;
            let part_path = resolve_part_path(opt_str(args, "part"));
            let pkg = DocxPackage::open(&file).map_err(|e| e.to_string())?;
            let doc_xml = pkg
                .read_part_string(&part_path)
                .map_err(|e| e.to_string())?;
            let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
            let (start_p, end_p) = parse_range(opt_str(args, "range"), idx.paragraphs.len())?;

            #[derive(Serialize)]
            struct ParaOut {
                index: usize,
                style: Option<String>,
                in_table: bool,
                text: String,
            }
            let items: Vec<ParaOut> = idx
                .paragraphs
                .iter()
                .skip(start_p)
                .take(end_p.saturating_sub(start_p))
                .map(|p| ParaOut {
                    index: p.index,
                    style: p.style.clone(),
                    in_table: p.in_table,
                    text: render_paragraph_compact(p.span.slice(&doc_xml), view),
                })
                .collect();
            serde_json::to_value(items).map_err(|e| e.to_string())
        }
        "wordx_search" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let pattern = req_str(args, "pattern")?;
            let use_regex = opt_bool(args, "regex", false);
            let view = parse_view(opt_str(args, "view"))?;
            let part_path = resolve_part_path(opt_str(args, "part"));
            let re = if use_regex {
                Some(Regex::new(pattern).map_err(|e| format!("invalid regex: {e}"))?)
            } else {
                None
            };
            let pkg = DocxPackage::open(&file).map_err(|e| e.to_string())?;
            let doc_xml = pkg
                .read_part_string(&part_path)
                .map_err(|e| e.to_string())?;
            let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
            #[derive(Serialize)]
            struct Hit {
                para_idx: usize,
                in_table: bool,
                style: Option<String>,
                text: String,
            }
            let mut hits = Vec::new();
            for p in &idx.paragraphs {
                let text = render_paragraph_compact(p.span.slice(&doc_xml), view);
                let matched = match &re {
                    Some(r) => r.is_match(&text),
                    None => text.contains(pattern),
                };
                if matched {
                    hits.push(Hit {
                        para_idx: p.index,
                        in_table: p.in_table,
                        style: p.style.clone(),
                        text,
                    });
                }
            }
            serde_json::to_value(hits).map_err(|e| e.to_string())
        }
        "wordx_validate" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let rep = build_validate_report(&file)?;
            serde_json::to_value(rep).map_err(|e| e.to_string())
        }
        "wordx_lint" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let profile = match opt_str(args, "profile") {
                Some("general") => LintProfile::General,
                Some("academic") => LintProfile::Academic,
                Some("nature") => LintProfile::Nature,
                Some(other) => return Err(format!("unknown lint profile '{other}'")),
                None => cfg.default_profile,
            };
            let pkg = DocxPackage::open(&file).map_err(|e| e.to_string())?;
            let doc_xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
            let issues = lint_document(&doc_xml, &idx, profile);
            serde_json::to_value(issues).map_err(|e| e.to_string())
        }
        "wordx_comments_list" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let pkg = DocxPackage::open(&file).map_err(|e| e.to_string())?;
            let comments = if pkg.has_part("word/comments.xml") {
                let cxml = pkg
                    .read_part_string("word/comments.xml")
                    .map_err(|e| e.to_string())?;
                let doc_xml = pkg
                    .read_part_string("word/document.xml")
                    .map_err(|e| e.to_string())?;
                parse_comments_with_anchors(&cxml, &doc_xml).map_err(|e| e.to_string())?
            } else {
                Vec::new()
            };
            serde_json::to_value(comments).map_err(|e| e.to_string())
        }
        "wordx_table_read" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let pkg = DocxPackage::open(&file).map_err(|e| e.to_string())?;
            let doc_xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
            if let Some(t_idx) = opt_usize(args, "table") {
                let tbl = idx
                    .tables
                    .get(t_idx)
                    .ok_or_else(|| format!("table index {t_idx} out of range"))?;
                let rows = parse_table_structure(&doc_xml, tbl.span).map_err(|e| e.to_string())?;
                serde_json::to_value(rows).map_err(|e| e.to_string())
            } else {
                #[derive(Serialize)]
                struct TblMeta {
                    index: usize,
                    rows: usize,
                    cols: usize,
                }
                let list: Vec<TblMeta> = idx
                    .tables
                    .iter()
                    .map(|t| TblMeta {
                        index: t.index,
                        rows: t.rows,
                        cols: t.cols,
                    })
                    .collect();
                serde_json::to_value(list).map_err(|e| e.to_string())
            }
        }
        "wordx_cite_list" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let pkg = DocxPackage::open(&file).map_err(|e| e.to_string())?;
            let doc_xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
            let cites = detect_citations(&doc_xml, &idx);
            serde_json::to_value(cites).map_err(|e| e.to_string())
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
            serde_json::to_value(info).map_err(|e| e.to_string())
        }
        "wordx_cite_search" => {
            let query = req_str(args, "query")?;
            let limit = opt_usize(args, "limit").unwrap_or(10);
            let explicit_db = match opt_str(args, "db") {
                Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                None => None,
            };
            let bib_file = match opt_str(args, "bib") {
                Some(p) => Some(sandbox.check_read_path(Path::new(p))?),
                None => None,
            };
            let (source, hits) = search_citations_data(
                query,
                limit,
                explicit_db.as_deref(),
                cfg.zotero_db_path.as_deref(),
                bib_file.as_deref(),
            )?;
            Ok(json!({ "source": source, "hits": hits }))
        }
        "wordx_figure_list" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let pkg = DocxPackage::open(&file).map_err(|e| e.to_string())?;
            let doc_xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            let rels_xml = pkg.read_part_string("word/_rels/document.xml.rels").ok();
            let figs = list_figures(&doc_xml, rels_xml.as_deref()).map_err(|e| e.to_string())?;
            serde_json::to_value(figs).map_err(|e| e.to_string())
        }
        "wordx_format_inspect" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let pkg = DocxPackage::open(&file).map_err(|e| e.to_string())?;
            let doc_xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
            let range_tuple = match opt_str(args, "range") {
                Some(r) => Some(parse_range(Some(r), idx.paragraphs.len())?),
                None => None,
            };
            let rep = inspect_formatting(&doc_xml, &idx, range_tuple).map_err(|e| e.to_string())?;
            serde_json::to_value(rep).map_err(|e| e.to_string())
        }
        "wordx_math_render" => {
            let latex = req_str(args, "latex")?;
            let display = opt_bool(args, "display", false);
            let omml = compile_latex_to_omml(latex, display).map_err(|e| e.to_string())?;
            let issues = lint_omml(&omml);
            if !issues.is_empty() {
                return Err(format!("generated OMML failed lint: {}", issues[0].message));
            }
            Ok(json!({ "omml": omml, "display": display }))
        }
        "wordx_edit_replace_text" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let track = opt_bool(args, "track", false);
            let author = opt_str(args, "author").unwrap_or(&cfg.author);
            let part_path = resolve_part_path(opt_str(args, "part"));
            let selector = ParaSelector::from_args(opt_str(args, "para"), opt_str(args, "anchor"))
                .map_err(|e| e.to_string())?;

            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let doc_xml = pkg
                .read_part_string(&part_path)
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
            };
            let (updated, rep) = edit_replace_text(
                &doc_xml,
                &idx,
                &selector,
                req_str(args, "old")?,
                req_str(args, "new")?,
                opt_bool(args, "all", false),
                &opts,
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
            let save_rep = commit_package(
                &mut pkg,
                &input,
                &dest,
                track,
                CommitOptions {
                    dry_run,
                    word_sync: false,
                    session_backup: cfg.session_backup,
                },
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
            let before = match opt_str(args, "position").unwrap_or("after") {
                "before" => true,
                "after" => false,
                other => return Err(format!("unknown position '{other}' (expected after|before)")),
            };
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
                mode: if opt_bool(args, "plain", false) {
                    RichMode::Plain
                } else {
                    RichMode::Markup
                },
                allow_citation_delete: false,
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
            let save_rep = commit_package(
                &mut pkg,
                &input,
                &dest,
                track,
                CommitOptions {
                    dry_run,
                    word_sync: false,
                    session_backup: cfg.session_backup,
                },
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
            };
            let (updated, rep) =
                edit_delete_paragraph(&doc_xml, &idx, &selector, &opts).map_err(|e| e.to_string())?;
            pkg.set_part_string("word/document.xml", &updated);
            let save_rep = commit_package(
                &mut pkg,
                &input,
                &dest,
                track,
                CommitOptions {
                    dry_run,
                    word_sync: false,
                    session_backup: cfg.session_backup,
                },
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
            let commit_opts = CommitOptions {
                dry_run,
                word_sync: false,
                session_backup: cfg.session_backup,
            };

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
                    };

                    let (updated, rep) = match action {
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
                            let checked = args
                                .get("checked")
                                .and_then(|v| v.as_bool())
                                .ok_or_else(|| {
                                    "missing boolean 'checked' for checkbox".to_string()
                                })?;
                            toggle_checkbox(&doc_xml, &idx, label, checked, &opts)
                                .map_err(|e| e.to_string())?
                        }
                        _ => unreachable!(),
                    };
                    pkg.set_part_string("word/document.xml", &updated);
                    let save_rep = commit_package(&mut pkg, &input, &dest, track, commit_opts)?;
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
                    let save_rep = commit_package(&mut pkg, &input, &dest, track, commit_opts)?;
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
                    let rep = apply_table_delete_row(&mut pkg, table, row)?;
                    let save_rep = commit_package(&mut pkg, &input, &dest, false, commit_opts)?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": save_rep.map(|r| r.destination.display().to_string())
                    }))
                }
                "style" => {
                    let table = opt_usize(args, "table").unwrap_or(0);
                    let preset = opt_str(args, "preset").unwrap_or("three-line");
                    let rep = apply_table_style(&mut pkg, table, preset)?;
                    let save_rep = commit_package(&mut pkg, &input, &dest, false, commit_opts)?;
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
                    let rep = apply_table_sync(
                        &mut pkg,
                        scope,
                        numbering,
                        chapter,
                        custom_label,
                        track,
                        author,
                    )?;
                    let save_rep = commit_package(&mut pkg, &input, &dest, track, commit_opts)?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": save_rep.map(|r| r.destination.display().to_string())
                    }))
                }
                "reorder" => {
                    let scope = opt_str(args, "scope").unwrap_or("main");
                    let rep = apply_table_reorder(
                        &mut pkg,
                        scope,
                        opt_str(args, "order"),
                        opt_str(args, "delete"),
                        opt_str(args, "numbering"),
                        opt_str(args, "chapter"),
                        opt_str(args, "custom_label"),
                        track,
                        author,
                    )?;
                    let save_rep = commit_package(&mut pkg, &input, &dest, track, commit_opts)?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": save_rep.map(|r| r.destination.display().to_string())
                    }))
                }
                "link" => {
                    let scope = opt_str(args, "scope").unwrap_or("main");
                    let rep = apply_table_link(
                        &mut pkg,
                        scope,
                        opt_str(args, "numbering"),
                        opt_str(args, "custom_label"),
                    )?;
                    let save_rep = commit_package(&mut pkg, &input, &dest, false, commit_opts)?;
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
                .ok_or_else(|| "missing string array 'keys'".to_string())?
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            let mode = match opt_str(args, "mode") {
                Some(m) => parse_citation_mode(m)?,
                None => cfg.citation_mode,
            };

            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let mut rep = apply_cite_inject(
                &mut pkg,
                opt_str(args, "para"),
                opt_str(args, "anchor"),
                opt_str(args, "after"),
                &keys,
                opt_str(args, "label"),
                mode,
                explicit_db.as_deref(),
                cfg.zotero_db_path.as_deref(),
                bib_file.as_deref(),
                opt_str(args, "style"),
                opt_bool(args, "superscript", true),
                track,
                author,
            )?;
            let save_rep = commit_package(
                &mut pkg,
                &input,
                &dest,
                track,
                CommitOptions {
                    dry_run,
                    word_sync: false,
                    session_backup: cfg.session_backup,
                },
            )?;
            rep.dry_run = dry_run;
            rep.destination = save_rep.map(|r| r.destination.display().to_string());
            serde_json::to_value(rep).map_err(|e| e.to_string())
        }
        "wordx_cite_unlink" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest = sandbox.check_write_path(Path::new(req_str(args, "output")?))?;
            let dry_run = opt_bool(args, "dry_run", false);
            let scope = parse_unlink_scope(opt_str(args, "kinds").unwrap_or("all"))?;

            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let doc_xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
            let (updated, rep) = unlink_citations(&doc_xml, &idx, scope).map_err(|e| e.to_string())?;
            pkg.set_part_string("word/document.xml", &updated);
            let save_rep = commit_package(
                &mut pkg,
                &input,
                &dest,
                false,
                CommitOptions {
                    dry_run,
                    word_sync: false,
                    session_backup: cfg.session_backup,
                },
            )?;
            Ok(json!({
                "fields_unlinked": rep.fields_unlinked,
                "sdt_unlinked": rep.sdt_unlinked,
                "dry_run": dry_run,
                "destination": save_rep.map(|r| r.destination.display().to_string())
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
                    let mut rep = apply_figure_replace(&mut pkg, fig_idx, &img, width_cm, height_cm)?;
                    let sr = commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        CommitOptions {
                            dry_run,
                            word_sync: false,
                            session_backup: cfg.session_backup,
                        },
                    )?;
                    rep.dry_run = dry_run;
                    rep.destination = sr.map(|r| r.destination.display().to_string());
                    serde_json::to_value(rep).map_err(|e| e.to_string())
                }
                "insert" => {
                    let img = sandbox.check_read_path(Path::new(req_str(args, "image")?))?;
                    let mut rep = apply_figure_insert(
                        &mut pkg,
                        &img,
                        opt_str(args, "para"),
                        opt_str(args, "anchor"),
                        width_cm,
                        height_cm,
                        opt_str(args, "caption"),
                        opt_str(args, "descr"),
                    )?;
                    let sr = commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        CommitOptions {
                            dry_run,
                            word_sync: false,
                            session_backup: cfg.session_backup,
                        },
                    )?;
                    rep.dry_run = dry_run;
                    rep.destination = sr.map(|r| r.destination.display().to_string());
                    serde_json::to_value(rep).map_err(|e| e.to_string())
                }
                "renumber" => {
                    let track = opt_bool(args, "track", false);
                    let author = opt_str(args, "author").unwrap_or(&cfg.author);
                    let from = opt_usize(args, "from");
                    let delta = args.get("delta").and_then(|v| v.as_i64()).map(|d| d as isize);
                    let rule = parse_renumber_rule(from, delta, opt_str(args, "map"))?;
                    let rep = apply_figure_renumber(&mut pkg, &rule, track, author)?;
                    let sr = commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        track,
                        CommitOptions {
                            dry_run,
                            word_sync: false,
                            session_backup: cfg.session_backup,
                        },
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "sync" => {
                    let track = opt_bool(args, "track", false);
                    let author = opt_str(args, "author").unwrap_or(&cfg.author);
                    let scope = opt_str(args, "scope").unwrap_or("main");
                    let custom_label = opt_str(args, "label").or_else(|| opt_str(args, "custom_label"));
                    let rep = apply_figure_sync(
                        &mut pkg,
                        scope,
                        opt_str(args, "numbering"),
                        opt_str(args, "chapter"),
                        custom_label,
                        track,
                        author,
                    )?;
                    let sr = commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        track,
                        CommitOptions {
                            dry_run,
                            word_sync: false,
                            session_backup: cfg.session_backup,
                        },
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "reorder" => {
                    let track = opt_bool(args, "track", false);
                    let author = opt_str(args, "author").unwrap_or(&cfg.author);
                    let scope = opt_str(args, "scope").unwrap_or("main");
                    let custom_label = opt_str(args, "label").or_else(|| opt_str(args, "custom_label"));
                    let rep = apply_figure_reorder(
                        &mut pkg,
                        scope,
                        opt_str(args, "order"),
                        opt_str(args, "delete"),
                        opt_str(args, "numbering"),
                        opt_str(args, "chapter"),
                        custom_label,
                        track,
                        author,
                    )?;
                    let sr = commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        track,
                        CommitOptions {
                            dry_run,
                            word_sync: false,
                            session_backup: cfg.session_backup,
                        },
                    )?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "link" => {
                    let scope = opt_str(args, "scope").unwrap_or("main");
                    let custom_label = opt_str(args, "label").or_else(|| opt_str(args, "custom_label"));
                    let rep = apply_figure_link(&mut pkg, scope, opt_str(args, "numbering"), custom_label)?;
                    let sr = commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        CommitOptions {
                            dry_run,
                            word_sync: false,
                            session_backup: cfg.session_backup,
                        },
                    )?;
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
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let target = req_str(args, "target")?;

            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let doc_xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;

            let (updated, rep) = match target {
                "text" => {
                    let scope = build_para_scope(
                        idx.paragraphs.len(),
                        opt_bool(args, "all", false),
                        opt_bool(args, "include_tables", false),
                        opt_str(args, "range"),
                        opt_str(args, "para"),
                        opt_str(args, "anchor"),
                        opt_str(args, "style"),
                    )?;
                    let spec = TextFormatSpec {
                        font: opt_str(args, "font").map(str::to_string),
                        east_asia: opt_str(args, "east_asia").map(str::to_string),
                        size_pt: opt_str(args, "size")
                            .map(parse_font_size_pt)
                            .transpose()
                            .map_err(|e| e.to_string())?,
                        color: opt_str(args, "color")
                            .map(normalize_color)
                            .transpose()
                            .map_err(|e| e.to_string())?,
                        bold: args.get("bold").and_then(|v| v.as_bool()),
                        italic: args.get("italic").and_then(|v| v.as_bool()),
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
                    };
                    format_text(&doc_xml, &idx, &scope, &spec).map_err(|e| e.to_string())?
                }
                "para" => {
                    let scope = build_para_scope(
                        idx.paragraphs.len(),
                        opt_bool(args, "all", false),
                        opt_bool(args, "include_tables", false),
                        opt_str(args, "range"),
                        opt_str(args, "para"),
                        opt_str(args, "anchor"),
                        opt_str(args, "style"),
                    )?;
                    let spec = ParaFormatSpec {
                        align: opt_str(args, "align")
                            .map(AlignKind::parse)
                            .transpose()
                            .map_err(|e| e.to_string())?,
                        line_spacing: opt_str(args, "line_spacing")
                            .map(LineSpacingSpec::parse)
                            .transpose()
                            .map_err(|e| e.to_string())?,
                        space_before_pt: args
                            .get("space_before")
                            .and_then(|v| v.as_f64())
                            .map(|pt| pt as f32),
                        space_after_pt: args
                            .get("space_after")
                            .and_then(|v| v.as_f64())
                            .map(|pt| pt as f32),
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
                    };
                    format_para(&doc_xml, &idx, &scope, &spec).map_err(|e| e.to_string())?
                }
                "page" => {
                    let m = opt_str(args, "margin")
                        .map(parse_length_twips)
                        .transpose()
                        .map_err(|e| e.to_string())?;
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
                        line_numbers: opt_str(args, "line_numbers")
                            .map(LineNumberMode::parse)
                            .transpose()
                            .map_err(|e| e.to_string())?,
                    };
                    format_page(&doc_xml, &spec).map_err(|e| e.to_string())?
                }
                "preset" => {
                    let preset = FormatPreset::parse(req_str(args, "preset")?)
                        .map_err(|e| e.to_string())?;
                    format_preset(&doc_xml, preset).map_err(|e| e.to_string())?
                }
                other => return Err(format!("unknown format_apply target '{other}'")),
            };

            pkg.set_part_string("word/document.xml", &updated);
            let sr = commit_package(
                &mut pkg,
                &input,
                &dest,
                false,
                CommitOptions {
                    dry_run,
                    word_sync: false,
                    session_backup: cfg.session_backup,
                },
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

            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let doc_xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
            let (accepted_xml, mut rep) =
                accept_all_revisions(&doc_xml, &idx).map_err(|e| e.to_string())?;
            pkg.set_part_string("word/document.xml", &accepted_xml);
            if strip_comments {
                rep.comments_stripped = strip_comments_from_package(&mut pkg)?;
            }
            let sr = commit_package(
                &mut pkg,
                &input,
                &dest,
                false,
                CommitOptions {
                    dry_run,
                    word_sync: false,
                    session_backup: cfg.session_backup,
                },
            )?;
            Ok(json!({
                "report": rep,
                "dry_run": dry_run,
                "destination": sr.map(|r| r.destination.display().to_string())
            }))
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
            let res = apply_comments_add(
                &mut pkg,
                opt_str(args, "para"),
                opt_str(args, "anchor"),
                opt_str(args, "target_text"),
                req_str(args, "text")?,
                author,
                opt_str(args, "initials"),
                opt_str(args, "reply_to"),
            )?;
            let sr = commit_package(
                &mut pkg,
                &input,
                &dest,
                false,
                CommitOptions {
                    dry_run,
                    word_sync: false,
                    session_backup: cfg.session_backup,
                },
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
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let rep = apply_xref_sync(&mut pkg)?;
                    let sr = commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        CommitOptions {
                            dry_run,
                            word_sync: false,
                            session_backup: cfg.session_backup,
                        },
                    )?;
                    Ok(json!({
                        "report": rep,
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
                    BatchOp::CiteInject { db, bib, .. } => {
                        if let Some(p) = db {
                            *p = sandbox.check_read_path(p)?;
                        }
                        if let Some(p) = bib {
                            *p = sandbox.check_read_path(p)?;
                        }
                    }
                    BatchOp::FigureReplace { image, .. }
                    | BatchOp::FigureInsert { image, .. } => {
                        *image = sandbox.check_read_path(image)?;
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
                CommitOptions {
                    dry_run,
                    word_sync: false,
                    session_backup: cfg.session_backup,
                },
            )?;
            serde_json::to_value(summary).map_err(|e| e.to_string())
        }
        "wordx_eq_xref" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let action = req_str(args, "action")?;
            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let commit_opts = CommitOptions {
                dry_run,
                word_sync: false,
                session_backup: cfg.session_backup,
            };

            match action {
                "sync" => {
                    let track = opt_bool(args, "track", false);
                    let author = opt_str(args, "author").unwrap_or(&cfg.author);
                    let rep = apply_eq_sync(&mut pkg, opt_str(args, "numbering"), track, author)?;
                    let sr = commit_package(&mut pkg, &input, &dest, track, commit_opts)?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                "link" => {
                    let rep = apply_eq_link(&mut pkg, opt_str(args, "numbering"))?;
                    let sr = commit_package(&mut pkg, &input, &dest, false, commit_opts)?;
                    Ok(json!({
                        "report": rep,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                other => Err(format!("unknown eq_xref action '{other}' (expected sync|link)")),
            }
        }
        "wordx_review_list" => {
            let file = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let pkg = DocxPackage::open(&file).map_err(|e| e.to_string())?;
            let doc_xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
            let items = list_revisions(&doc_xml, &idx);
            serde_json::to_value(items).map_err(|e| e.to_string())
        }
        "wordx_review_accept" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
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
            let rep = apply_review_accept(&mut pkg, ids, author)?;
            let sr = commit_package(
                &mut pkg,
                &input,
                &dest,
                false,
                CommitOptions {
                    dry_run,
                    word_sync: false,
                    session_backup: cfg.session_backup,
                },
            )?;
            Ok(json!({
                "report": rep,
                "dry_run": dry_run,
                "destination": sr.map(|r| r.destination.display().to_string())
            }))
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
            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let rep = apply_review_reject(&mut pkg, ids, author, all)?;
            let sr = commit_package(
                &mut pkg,
                &input,
                &dest,
                false,
                CommitOptions {
                    dry_run,
                    word_sync: false,
                    session_backup: cfg.session_backup,
                },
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
            let sr = commit_package(
                &mut pkg,
                &old_file,
                &dest,
                has_changes,
                CommitOptions {
                    dry_run,
                    word_sync: false,
                    session_backup: cfg.session_backup,
                },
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
                    let pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let items = if pkg.has_part(kind.part_path()) {
                        let notes_xml = pkg
                            .read_part_string(kind.part_path())
                            .map_err(|e| e.to_string())?;
                        let doc_xml = pkg
                            .read_part_string("word/document.xml")
                            .map_err(|e| e.to_string())?;
                        list_notes(&notes_xml, &doc_xml, kind).map_err(|e| e.to_string())?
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
                    let sr = commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        CommitOptions {
                            dry_run,
                            word_sync: false,
                            session_backup: cfg.session_backup,
                        },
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
                    let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    apply_footnote_delete(&mut pkg, id, endnote)?;
                    let sr = commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        CommitOptions {
                            dry_run,
                            word_sync: false,
                            session_backup: cfg.session_backup,
                        },
                    )?;
                    Ok(json!({
                        "id": id,
                        "endnote": endnote,
                        "dry_run": dry_run,
                        "destination": sr.map(|r| r.destination.display().to_string())
                    }))
                }
                other => Err(format!(
                    "unknown wordx_footnote action '{other}' (expected list|add|delete)"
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
            let sr = commit_package(
                &mut pkg,
                &input,
                &dest,
                false,
                CommitOptions {
                    dry_run,
                    word_sync: false,
                    session_backup: cfg.session_backup,
                },
            )?;
            Ok(json!({
                "comment_id": comment_id,
                "done": !reopen,
                "changed": changed,
                "dry_run": dry_run,
                "destination": sr.map(|r| r.destination.display().to_string())
            }))
        }
        "wordx_sanitize" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let inspect_only = opt_bool(args, "inspect_only", false);
            if inspect_only {
                let pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                let rep = inspect_package_metadata(&pkg)?;
                return serde_json::to_value(rep).map_err(|e| e.to_string());
            }
            let dest_raw = opt_str(args, "output")
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            let dest = sandbox.check_write_path(&dest_raw)?;
            let dry_run = opt_bool(args, "dry_run", false);
            let mut pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
            let rep = apply_sanitize(
                &mut pkg,
                opt_str(args, "anonymize_authors"),
                opt_bool(args, "strip_rsids", false),
            )?;
            let sr = commit_package(
                &mut pkg,
                &input,
                &dest,
                false,
                CommitOptions {
                    dry_run,
                    word_sync: false,
                    session_backup: cfg.session_backup,
                },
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
                    let pkg = DocxPackage::open(&input).map_err(|e| e.to_string())?;
                    let doc_xml = pkg
                        .read_part_string("word/document.xml")
                        .map_err(|e| e.to_string())?;
                    let rels_xml = if pkg.has_part("word/_rels/document.xml.rels") {
                        pkg.read_part_string("word/_rels/document.xml.rels")
                            .map_err(|e| e.to_string())?
                    } else {
                        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#.to_string()
                    };
                    let items = list_hyperlinks(&doc_xml, &rels_xml).map_err(|e| e.to_string())?;
                    serde_json::to_value(items).map_err(|e| e.to_string())
                }
                "check" => {
                    let rep = build_link_check_report(&input)?;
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
                    let sr = commit_package(
                        &mut pkg,
                        &input,
                        &dest,
                        false,
                        CommitOptions {
                            dry_run,
                            word_sync: false,
                            session_backup: cfg.session_backup,
                        },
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
                other => Err(format!(
                    "unknown wordx_link action '{other}' (expected list|add|check)"
                )),
            }
        }
        "wordx_export" => {
            let input = sandbox.check_read_path(Path::new(req_str(args, "file")?))?;
            let action = req_str(args, "action")?;
            match action {
                "pdf" => {
                    let out_pdf = sandbox.check_write_path(Path::new(req_str(args, "output")?))?;
                    let rep = apply_export_pdf(&input, &out_pdf)?;
                    serde_json::to_value(rep).map_err(|e| e.to_string())
                }
                "pages" => {
                    let out_dir = sandbox.check_write_path(Path::new(req_str(args, "out_dir")?))?;
                    let dpi = opt_usize(args, "dpi").unwrap_or(150) as u32;
                    let rep = apply_export_pages(&input, &out_dir, dpi)?;
                    serde_json::to_value(rep).map_err(|e| e.to_string())
                }
                other => Err(format!(
                    "unknown wordx_export action '{other}' (expected pdf|pages)"
                )),
            }
        }
        other => Err(format!("unknown wordx MCP tool '{other}'")),
    }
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

pub fn tool_definitions() -> Vec<Value> {
    vec![
        tool_def(
            "wordx_inspect",
            "Inspect .docx package parts, namespaces, mc:Ignorable integrity, math, citations, and Track Changes stats.",
            json!({ "file": { "type": "string" } }),
            &["file"],
        ),
        tool_def(
            "wordx_read",
            "Read .docx paragraphs in compact JSON format with view=final|original|markup and optional part=body|header1|footer1|footnotes|endnotes.",
            json!({
                "file": { "type": "string" },
                "range": { "type": "string", "description": "Optional range like p0..p40" },
                "part": { "type": "string", "description": "Optional part: body|header1|footer1|footnotes|endnotes|word/..." },
                "view": { "type": "string", "enum": ["final", "original", "markup"] }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_search",
            "Search paragraphs in a .docx part by literal substring or regex.",
            json!({
                "file": { "type": "string" },
                "pattern": { "type": "string" },
                "part": { "type": "string", "description": "Optional part: body|header1|footer1|footnotes|endnotes|word/..." },
                "regex": { "type": "boolean" },
                "view": { "type": "string", "enum": ["final", "original", "markup"] }
            }),
            &["file", "pattern"],
        ),
        tool_def(
            "wordx_validate",
            "Validate OOXML well-formedness, mc:Ignorable namespaces, and all Zotero/EndNote/Mendeley/NoteExpress fields.",
            json!({ "file": { "type": "string" } }),
            &["file"],
        ),
        tool_def(
            "wordx_lint",
            "Run general, academic, or nature-style manuscript linter.",
            json!({
                "file": { "type": "string" },
                "profile": { "type": "string", "enum": ["general", "academic", "nature"] }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_comments_list",
            "List review comments from word/comments.xml.",
            json!({ "file": { "type": "string" } }),
            &["file"],
        ),
        tool_def(
            "wordx_table_read",
            "List tables in a .docx file or read cell matrix of a specific table index.",
            json!({
                "file": { "type": "string" },
                "table": { "type": "integer", "minimum": 0 }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_cite_list",
            "List detected citation and bibliography fields across Zotero, EndNote, Mendeley, and NoteExpress.",
            json!({ "file": { "type": "string" } }),
            &["file"],
        ),
        tool_def(
            "wordx_cite_db_info",
            "Inspect local Zotero SQLite database discovery path, userID, and item counts (read-only).",
            json!({ "db": { "type": "string" } }),
            &[],
        ),
        tool_def(
            "wordx_cite_search",
            "Search local Zotero SQLite or an external .bib/.ris file (read-only).",
            json!({
                "query": { "type": "string" },
                "limit": { "type": "integer", "minimum": 1 },
                "db": { "type": "string" },
                "bib": { "type": "string" }
            }),
            &["query"],
        ),
        tool_def(
            "wordx_figure_list",
            "List DrawingML figures with paragraph index, rId, media target, and dimensions.",
            json!({ "file": { "type": "string" } }),
            &["file"],
        ),
        tool_def(
            "wordx_format_inspect",
            "Inspect page layout, fonts, sizes, colors, alignment, and line spacing.",
            json!({
                "file": { "type": "string" },
                "range": { "type": "string" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_math_render",
            "Compile LaTeX-subset expression into native Word OMML (<m:oMath> / <m:oMathPara>).",
            json!({
                "latex": { "type": "string" },
                "display": { "type": "boolean" }
            }),
            &["latex"],
        ),
        tool_def(
            "wordx_edit_replace_text",
            "Surgically replace text inside a target paragraph (supports body/header/footer/footnotes, Track Changes, and inline LaTeX math).",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "part": { "type": "string" },
                "para": { "type": "string" },
                "anchor": { "type": "string" },
                "old": { "type": "string" },
                "new": { "type": "string" },
                "all": { "type": "boolean" },
                "plain": { "type": "boolean" },
                "track": { "type": "boolean" },
                "author": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "old", "new"],
        ),
        tool_def(
            "wordx_edit_insert_paragraph",
            "Insert a new style-matched paragraph before or after an anchor paragraph.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "para": { "type": "string" },
                "anchor": { "type": "string" },
                "text": { "type": "string" },
                "position": { "type": "string", "enum": ["after", "before"] },
                "plain": { "type": "boolean" },
                "track": { "type": "boolean" },
                "author": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "text", "position"],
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
                "dry_run": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_table_edit",
            "Modify table cells, insert/append/delete rows, apply three-line style, sync/reorder/link table xrefs, or toggle checkboxes.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "action": { "type": "string", "enum": ["set_cell", "append_row", "insert_row", "delete_row", "style", "sync", "reorder", "link", "checkbox"] },
                "table": { "type": "integer" },
                "row": { "type": "integer" },
                "before_row": { "type": "integer" },
                "col": { "type": "integer" },
                "text": { "type": "string" },
                "cells": { "type": "array", "items": { "type": "string" } },
                "preset": { "type": "string" },
                "scope": { "type": "string", "enum": ["main", "extended_data", "supplementary"] },
                "order": { "type": "string" },
                "delete": { "type": "string" },
                "numbering": { "type": "string", "enum": ["auto", "flat", "chapter"] },
                "chapter": { "type": "string" },
                "custom_label": { "type": "string" },
                "label": { "type": "string" },
                "checked": { "type": "boolean" },
                "markup": { "type": "boolean" },
                "track": { "type": "boolean" },
                "author": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "action"],
        ),
        tool_def(
            "wordx_cite_inject",
            "Inject a live Zotero CSL field, yellow placeholder, or EndNote CWYW temporary citation.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "para": { "type": "string" },
                "anchor": { "type": "string" },
                "after": { "type": "string" },
                "keys": { "type": "array", "items": { "type": "string" } },
                "label": { "type": "string" },
                "mode": { "type": "string", "enum": ["live", "placeholder", "endnote"] },
                "db": { "type": "string" },
                "bib": { "type": "string" },
                "style": { "type": "string" },
                "superscript": { "type": "boolean" },
                "track": { "type": "boolean" },
                "author": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "keys"],
        ),
        tool_def(
            "wordx_cite_unlink",
            "Unlink dynamic citation fields into plain static text for journal submission.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "kinds": { "type": "string", "enum": ["all", "zotero", "endnote", "mendeley", "noteexpress"] },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "output"],
        ),
        tool_def(
            "wordx_figure_edit",
            "Replace figure media, insert DrawingML figure, renumber, sync auto, physically reorder/delete, or link native SEQ/REF xrefs.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "action": { "type": "string", "enum": ["replace", "insert", "renumber", "sync", "reorder", "link"] },
                "figure": { "type": "integer" },
                "image": { "type": "string" },
                "para": { "type": "string" },
                "anchor": { "type": "string" },
                "width_cm": { "type": "number" },
                "height_cm": { "type": "number" },
                "caption": { "type": "string" },
                "descr": { "type": "string" },
                "from": { "type": "integer" },
                "delta": { "type": "integer" },
                "map": { "type": "string" },
                "scope": { "type": "string", "enum": ["main", "extended_data", "supplementary"] },
                "order": { "type": "string" },
                "delete": { "type": "string" },
                "numbering": { "type": "string", "enum": ["auto", "flat", "chapter"] },
                "chapter": { "type": "string" },
                "label": { "type": "string" },
                "track": { "type": "boolean" },
                "author": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "action"],
        ),
        tool_def(
            "wordx_comments_add",
            "Add a reviewer comment (or threaded reply) anchored to a paragraph or target substring.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "para": { "type": "string" },
                "anchor": { "type": "string" },
                "target_text": { "type": "string" },
                "text": { "type": "string" },
                "author": { "type": "string" },
                "initials": { "type": "string" },
                "reply_to": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "text"],
        ),
        tool_def(
            "wordx_xref_sync",
            "List native Word SEQ/REF cross-reference fields or sync display text and enable updateFields.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "action": { "type": "string", "enum": ["list", "sync"] },
                "dry_run": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_format_apply",
            "Apply text font/size/color, paragraph alignment/spacing/indent, page layout, or typography preset.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "target": { "type": "string", "enum": ["text", "para", "page", "preset"] },
                "all": { "type": "boolean" },
                "include_tables": { "type": "boolean" },
                "range": { "type": "string" },
                "para": { "type": "string" },
                "anchor": { "type": "string" },
                "style": { "type": "string" },
                "font": { "type": "string" },
                "east_asia": { "type": "string" },
                "size": { "type": "string" },
                "color": { "type": "string" },
                "bold": { "type": "boolean" },
                "italic": { "type": "boolean" },
                "underline": { "type": "string" },
                "highlight": { "type": "string" },
                "align": { "type": "string" },
                "line_spacing": { "type": "string" },
                "space_before": { "type": "number" },
                "space_after": { "type": "number" },
                "first_line": { "type": "string" },
                "left_indent": { "type": "string" },
                "right_indent": { "type": "string" },
                "set_style": { "type": "string" },
                "paper": { "type": "string" },
                "orientation": { "type": "string" },
                "margin": { "type": "string" },
                "margin_top": { "type": "string" },
                "margin_bottom": { "type": "string" },
                "margin_left": { "type": "string" },
                "margin_right": { "type": "string" },
                "line_numbers": { "type": "string" },
                "preset": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "target"],
        ),
        tool_def(
            "wordx_review_accept_all",
            "Accept all Track Changes revisions (and optionally strip comments) with hazard detection.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "strip_comments": { "type": "boolean" },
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
                "dry_run": { "type": "boolean" }
            }),
            &["file", "ops"],
        ),
        tool_def(
            "wordx_eq_xref",
            "Auto-sync equation numbers 1..N across <m:eqArr> #(n) and prose mentions, or link into native bookmarks + SEQ/REF fields.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "action": { "type": "string", "enum": ["sync", "link"] },
                "numbering": { "type": "string", "enum": ["auto", "flat", "chapter"] },
                "track": { "type": "boolean" },
                "author": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "action"],
        ),
        tool_def(
            "wordx_review_list",
            "List every Track Changes <w:ins>/<w:del> revision with id, kind, author, date, paragraph index, and text.",
            json!({ "file": { "type": "string" } }),
            &["file"],
        ),
        tool_def(
            "wordx_review_accept",
            "Selectively accept Track Changes revisions matching ids and/or author.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "ids": { "type": "array", "items": { "type": "string" } },
                "author": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_review_reject",
            "Selectively reject Track Changes revisions matching ids and/or author (or all=true).",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "ids": { "type": "array", "items": { "type": "string" } },
                "author": { "type": "string" },
                "all": { "type": "boolean" },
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
                "dry_run": { "type": "boolean" }
            }),
            &["old_file", "new_file", "output"],
        ),
        tool_def(
            "wordx_footnote",
            "List, add, or delete footnotes (or endnotes when endnote=true).",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "action": { "type": "string", "enum": ["list", "add", "delete"] },
                "para": { "type": "string" },
                "anchor": { "type": "string" },
                "after": { "type": "string" },
                "text": { "type": "string" },
                "id": { "type": "integer" },
                "endnote": { "type": "boolean" },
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
                "dry_run": { "type": "boolean" }
            }),
            &["file", "id"],
        ),
        tool_def(
            "wordx_sanitize",
            "Inspect or strip identifying core.xml/app.xml metadata, anonymize authors, and strip rsid attributes.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "inspect_only": { "type": "boolean" },
                "anonymize_authors": { "type": "string" },
                "strip_rsids": { "type": "boolean" },
                "dry_run": { "type": "boolean" }
            }),
            &["file"],
        ),
        tool_def(
            "wordx_link",
            "List, add, or validate external hyperlinks against word/_rels/document.xml.rels.",
            json!({
                "file": { "type": "string" },
                "output": { "type": "string" },
                "action": { "type": "string", "enum": ["list", "add", "check"] },
                "para": { "type": "string" },
                "anchor": { "type": "string" },
                "target_text": { "type": "string" },
                "url": { "type": "string" },
                "dry_run": { "type": "boolean" }
            }),
            &["file", "action"],
        ),
        tool_def(
            "wordx_export",
            "Export .docx to PDF or render .docx/.pdf pages to PNG images.",
            json!({
                "file": { "type": "string" },
                "action": { "type": "string", "enum": ["pdf", "pages"] },
                "output": { "type": "string" },
                "out_dir": { "type": "string" },
                "dpi": { "type": "integer", "minimum": 1 }
            }),
            &["file", "action"],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn sandbox_blocks_outside_paths_and_readonly_writes() {
        let dir = std::env::temp_dir().join("wordx_mcp_sandbox_test");
        fs::create_dir_all(&dir).unwrap();
        let inside = dir.join("ok.docx");
        fs::write(&inside, b"stub").unwrap();

        let ro = McpSandbox::new(&[dir.clone()], true).unwrap();
        assert!(ro.check_read_path(&inside).is_ok());
        assert!(ro.check_write_path(&inside).is_err());
        assert!(ro.check_read_path(Path::new("/etc/hosts")).is_err());

        let rw = McpSandbox::new(&[dir.clone()], false).unwrap();
        assert!(rw.check_write_path(&dir.join("new_out.docx")).is_ok());
        assert!(rw.check_write_path(&dir.join("../escape.docx")).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mcp_stdio_session_handles_initialize_list_and_calls() {
        let dir = std::env::temp_dir().join("wordx_mcp_session_test");
        fs::create_dir_all(&dir).unwrap();
        let sandbox = McpSandbox::new(&[dir.clone()], false).unwrap();
        let cfg = WordxConfig::default();

        let input_lines = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#, "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#, "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"wordx_math_render","arguments":{"latex":"\\psi^{KE}"}}}"#, "\n",
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"wordx_inspect","arguments":{"file":"/etc/hosts"}}}"#, "\n"
        );

        let mut output = Vec::new();
        run_mcp_server(Cursor::new(input_lines.as_bytes()), &mut output, &sandbox, &cfg).unwrap();
        let out_str = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = out_str.lines().collect();
        // Notification produced no response, so 4 responses expected
        assert_eq!(lines.len(), 4);

        let init: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "wordx");

        let list: Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 35);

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
}
