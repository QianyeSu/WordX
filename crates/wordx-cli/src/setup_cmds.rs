use std::path::{Path, PathBuf};

use clap::ValueEnum;
use serde::Serialize;
use serde_json::{Map, Value, json};
use wordx_pkg::write_bytes_atomic;

use crate::output;

/// Bundled companion agent workflow skill embedded into the standalone `wordx` binary.
pub const BUNDLED_SKILL_MD: &str = include_str!("../../../skills/wordx/SKILL.md");

const VALID_TOOLSETS: &[&str] = &["core", "cite", "xref", "review", "layout", "all"];

/// Supported MCP client targets for `wordx setup`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SetupClient {
    ClaudeCode,
    Cursor,
    Antigravity,
    ClaudeDesktop,
}

impl SetupClient {
    /// Returns the canonical kebab-case CLI identifier for this client.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Cursor => "cursor",
            Self::Antigravity => "antigravity",
            Self::ClaudeDesktop => "claude-desktop",
        }
    }
}

/// Options controlling `wordx setup` execution.
#[derive(Debug, Clone)]
pub struct SetupOptions {
    pub client: SetupClient,
    pub config_path: Option<PathBuf>,
    pub skill_dir: Option<PathBuf>,
    pub skip_skill: bool,
    pub force: bool,
    pub no_backup: bool,
    pub dry_run: bool,
    pub json: bool,
    pub allow_dirs: Vec<PathBuf>,
    pub allow_read_dirs: Vec<PathBuf>,
    pub allow_write_dirs: Vec<PathBuf>,
    pub read_only: bool,
    pub author: Option<String>,
    pub toolsets: Vec<String>,
    pub untrusted_fence: bool,
    pub no_overwrite: bool,
}

/// Machine-readable report emitted by `wordx setup --json`.
#[derive(Debug, Clone, Serialize)]
pub struct SetupReport {
    pub ok: bool,
    pub client: SetupClient,
    pub dry_run: bool,
    pub config_path: PathBuf,
    pub config_status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_backup_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_diff: Option<String>,
    pub server_entry: Value,
    pub skill_path: Option<PathBuf>,
    pub skill_status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill_backup_path: Option<PathBuf>,
}

fn default_base_dir() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| {
                "APPDATA environment variable is not set; pass --config-path and --skill-dir explicitly"
                    .to_string()
            })
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| {
            "HOME environment variable is not set; pass --config-path and --skill-dir explicitly"
                .to_string()
        })
    }
}

fn default_config_path_from_base(client: SetupClient, base_dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        match client {
            SetupClient::ClaudeCode => base_dir.join("Claude").join("claude_code_config.json"),
            SetupClient::Cursor => base_dir.join("Cursor").join("mcp.json"),
            SetupClient::Antigravity => base_dir.join("antigravity").join("mcp_config.json"),
            SetupClient::ClaudeDesktop => {
                base_dir.join("Claude").join("claude_desktop_config.json")
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        match client {
            SetupClient::ClaudeCode => base_dir.join(".claude.json"),
            SetupClient::Cursor => base_dir.join(".cursor").join("mcp.json"),
            SetupClient::Antigravity => base_dir
                .join(".gemini")
                .join("antigravity")
                .join("mcp_config.json"),
            SetupClient::ClaudeDesktop => base_dir
                .join("Library")
                .join("Application Support")
                .join("Claude")
                .join("claude_desktop_config.json"),
        }
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        match client {
            SetupClient::ClaudeCode => base_dir.join(".claude.json"),
            SetupClient::Cursor => base_dir.join(".cursor").join("mcp.json"),
            SetupClient::Antigravity => base_dir
                .join(".gemini")
                .join("antigravity")
                .join("mcp_config.json"),
            SetupClient::ClaudeDesktop => base_dir
                .join(".config")
                .join("Claude")
                .join("claude_desktop_config.json"),
        }
    }
}

fn default_skill_dir_from_base(client: SetupClient, base_dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        match client {
            SetupClient::ClaudeCode | SetupClient::ClaudeDesktop => {
                base_dir.join("Claude").join("skills").join("wordx")
            }
            SetupClient::Cursor => base_dir.join("Cursor").join("skills").join("wordx"),
            SetupClient::Antigravity => base_dir.join("antigravity").join("skills").join("wordx"),
        }
    }
    #[cfg(not(windows))]
    {
        match client {
            SetupClient::ClaudeCode | SetupClient::ClaudeDesktop => {
                base_dir.join(".claude").join("skills").join("wordx")
            }
            SetupClient::Cursor => base_dir.join(".cursor").join("skills").join("wordx"),
            SetupClient::Antigravity => base_dir
                .join(".gemini")
                .join("antigravity")
                .join("skills")
                .join("wordx"),
        }
    }
}

/// Resolves the `wordx` executable command path for MCP client configs.
///
/// Prefers the current executable's absolute path when valid UTF-8 so GUI MCP
/// clients with minimal `PATH` can launch `wordx`, falling back to `"wordx"`.
pub fn resolve_wordx_command() -> String {
    match std::env::current_exe() {
        Ok(exe) => match exe.to_str() {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => "wordx".to_string(),
        },
        Err(_) => "wordx".to_string(),
    }
}

fn normalize_toolsets(toolsets: &[String]) -> Result<Option<String>, String> {
    if toolsets.is_empty() {
        return Ok(None);
    }
    let mut normalized = Vec::with_capacity(toolsets.len());
    for raw in toolsets {
        for part in raw.split(',') {
            let trimmed = part.trim().to_ascii_lowercase();
            if trimmed.is_empty() {
                continue;
            }
            if !VALID_TOOLSETS.contains(&trimmed.as_str()) {
                return Err(format!(
                    "unknown MCP toolset '{trimmed}' (expected one of: {})",
                    VALID_TOOLSETS.join(", ")
                ));
            }
            if !normalized.contains(&trimmed) {
                normalized.push(trimmed);
            }
        }
    }
    if normalized.is_empty() {
        Ok(None)
    } else {
        Ok(Some(normalized.join(",")))
    }
}

fn build_mcp_args(opts: &SetupOptions) -> Result<Vec<String>, String> {
    let mut args = vec!["mcp".to_string()];
    for dir in &opts.allow_dirs {
        args.push("--allow-dir".to_string());
        args.push(dir.to_string_lossy().into_owned());
    }
    for dir in &opts.allow_read_dirs {
        args.push("--allow-read-dir".to_string());
        args.push(dir.to_string_lossy().into_owned());
    }
    for dir in &opts.allow_write_dirs {
        args.push("--allow-write-dir".to_string());
        args.push(dir.to_string_lossy().into_owned());
    }
    if opts.read_only {
        args.push("--read-only".to_string());
    }
    if let Some(author) = opts
        .author
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.push("--author".to_string());
        args.push(author.to_string());
    }
    if let Some(toolset_csv) = normalize_toolsets(&opts.toolsets)? {
        args.push("--toolset".to_string());
        args.push(toolset_csv);
    }
    if opts.untrusted_fence {
        args.push("--untrusted-fence".to_string());
    }
    if opts.no_overwrite {
        args.push("--no-overwrite".to_string());
    }
    Ok(args)
}

const MAX_SYMLINK_DEPTH: usize = 40;
const DIFF_CONTEXT_LINES: usize = 3;
const MAX_LCS_CELLS: usize = 250_000;

fn resolve_write_target(path: &Path) -> Result<PathBuf, String> {
    let mut current = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_DEPTH {
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link_target = std::fs::read_link(&current)
                    .map_err(|e| format!("failed to read symlink '{}': {e}", current.display()))?;
                current = if link_target.is_absolute() {
                    link_target
                } else {
                    current
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."))
                        .join(link_target)
                };
            }
            Ok(_) => return Ok(current),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(current),
            Err(e) => {
                return Err(format!(
                    "failed to inspect target path '{}': {e}",
                    current.display()
                ));
            }
        }
    }
    Err(format!(
        "too many levels of symbolic links while resolving '{}'",
        path.display()
    ))
}

fn setup_backup_path(resolved_target: &Path) -> PathBuf {
    let parent = resolved_target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = resolved_target
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty());
    let ext = resolved_target
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty());
    match (stem, ext) {
        (Some(stem), Some(ext)) => parent.join(format!("{stem}.backup_session.{ext}")),
        (Some(stem), None) => parent.join(format!("{stem}.backup_session")),
        _ => parent.join("setup.backup_session"),
    }
}

#[derive(Debug)]
struct JsonObjectEntry {
    key: String,
    key_start: usize,
    val_start: usize,
    val_end: usize,
}

fn skip_json_ws(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
        pos += 1;
    }
    pos
}

fn skip_json_string(bytes: &[u8], start: usize) -> Result<usize, String> {
    if bytes.get(start) != Some(&b'"') {
        return Err("expected JSON string".to_string());
    }
    let mut pos = start + 1;
    while pos < bytes.len() {
        match bytes[pos] {
            b'\\' => {
                pos += 2;
            }
            b'"' => return Ok(pos + 1),
            _ => pos += 1,
        }
    }
    Err("unterminated JSON string".to_string())
}

fn skip_json_value(bytes: &[u8], start: usize) -> Result<usize, String> {
    let pos = skip_json_ws(bytes, start);
    let Some(&first) = bytes.get(pos) else {
        return Err("unexpected end of JSON value".to_string());
    };
    match first {
        b'"' => skip_json_string(bytes, pos),
        b'{' | b'[' => {
            let mut cur = pos + 1;
            let mut depth = 1usize;
            while cur < bytes.len() && depth > 0 {
                match bytes[cur] {
                    b'"' => cur = skip_json_string(bytes, cur)?,
                    b'{' | b'[' => {
                        depth += 1;
                        cur += 1;
                    }
                    b'}' | b']' => {
                        depth -= 1;
                        cur += 1;
                    }
                    _ => cur += 1,
                }
            }
            if depth == 0 {
                Ok(cur)
            } else {
                Err("unterminated JSON container".to_string())
            }
        }
        _ => {
            let mut cur = pos;
            while cur < bytes.len()
                && !matches!(
                    bytes[cur],
                    b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}' | b']'
                )
            {
                cur += 1;
            }
            Ok(cur)
        }
    }
}

fn scan_json_object(raw: &str, open_brace: usize) -> Result<(Vec<JsonObjectEntry>, usize), String> {
    let bytes = raw.as_bytes();
    if bytes.get(open_brace) != Some(&b'{') {
        return Err("expected '{' at JSON object start".to_string());
    }
    let mut pos = skip_json_ws(bytes, open_brace + 1);
    let mut entries = Vec::new();
    if bytes.get(pos) == Some(&b'}') {
        return Ok((entries, pos));
    }
    loop {
        let key_start = pos;
        let key_end = skip_json_string(bytes, key_start)?;
        let key: String = serde_json::from_str(&raw[key_start..key_end])
            .map_err(|e| format!("failed to decode JSON object key: {e}"))?;
        pos = skip_json_ws(bytes, key_end);
        if bytes.get(pos) != Some(&b':') {
            return Err("expected ':' after JSON object key".to_string());
        }
        let val_start = skip_json_ws(bytes, pos + 1);
        let val_end = skip_json_value(bytes, val_start)?;
        entries.push(JsonObjectEntry {
            key,
            key_start,
            val_start,
            val_end,
        });
        pos = skip_json_ws(bytes, val_end);
        match bytes.get(pos) {
            Some(&b',') => {
                pos = skip_json_ws(bytes, pos + 1);
            }
            Some(&b'}') => return Ok((entries, pos)),
            _ => return Err("expected ',' or '}' in JSON object".to_string()),
        }
    }
}

fn detect_newline(raw: &str) -> &'static str {
    if raw.contains("\r\n") { "\r\n" } else { "\n" }
}

fn line_indent_before(raw: &str, byte_pos: usize) -> Option<&str> {
    let prefix = &raw[..byte_pos];
    let line_start = prefix.rfind('\n').map_or(0, |idx| idx + 1);
    let indent = &prefix[line_start..];
    if indent.bytes().all(|b| matches!(b, b' ' | b'\t')) {
        Some(indent)
    } else {
        None
    }
}

fn detect_indent_unit(root_indent: Option<&str>, nested_indent: Option<&str>) -> String {
    if let (Some(root), Some(nested)) = (root_indent, nested_indent)
        && let Some(step) = nested.strip_prefix(root)
        && !step.is_empty()
    {
        return step.to_string();
    }
    if let Some(root) = root_indent
        && !root.is_empty()
    {
        return root.to_string();
    }
    if let Some(nested) = nested_indent
        && !nested.is_empty()
    {
        if nested.starts_with('\t') {
            return "\t".to_string();
        }
        return nested.to_string();
    }
    "  ".to_string()
}

fn reindent_json_value(
    value: &Value,
    base_indent: &str,
    indent_unit: &str,
    newline: &str,
) -> Result<String, String> {
    let pretty = serde_json::to_string_pretty(value)
        .map_err(|e| format!("failed to serialize MCP config JSON: {e}"))?;
    let mut out = String::with_capacity(pretty.len() + 32);
    for (idx, line) in pretty.lines().enumerate() {
        if idx > 0 {
            out.push_str(newline);
            let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
            let depth = leading_spaces / 2;
            let remainder = leading_spaces % 2;
            out.push_str(base_indent);
            for _ in 0..depth {
                out.push_str(indent_unit);
            }
            for _ in 0..remainder {
                out.push(' ');
            }
            out.push_str(&line[leading_spaces..]);
        } else {
            out.push_str(line);
        }
    }
    Ok(out)
}

fn patch_existing_json_config(
    raw: &str,
    server_entry: &Value,
    expected_root: &Value,
) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let root_open = skip_json_ws(bytes, 0);
    let (root_entries, root_close) = scan_json_object(raw, root_open)?;
    let newline = detect_newline(raw);
    let root_is_multiline = raw[root_open..=root_close].contains('\n');
    let root_entry_indent = root_entries
        .first()
        .and_then(|e| line_indent_before(raw, e.key_start));
    let root_close_indent = line_indent_before(raw, root_close).unwrap_or("");

    let patched = if let Some(servers_entry) =
        root_entries.iter().rev().find(|e| e.key == "mcpServers")
    {
        let servers_line_indent = line_indent_before(raw, servers_entry.key_start)
            .or(root_entry_indent)
            .unwrap_or("  ");
        if bytes.get(servers_entry.val_start) == Some(&b'{') {
            let (server_entries, servers_close) = scan_json_object(raw, servers_entry.val_start)?;
            let servers_is_multiline = raw[servers_entry.val_start..=servers_close].contains('\n');
            let server_entry_indent = server_entries
                .first()
                .and_then(|e| line_indent_before(raw, e.key_start));
            let indent_unit = detect_indent_unit(root_entry_indent, server_entry_indent);

            if let Some(wordx_entry) = server_entries.iter().rev().find(|e| e.key == "wordx") {
                let replacement = if servers_is_multiline {
                    let entry_indent = line_indent_before(raw, wordx_entry.key_start)
                        .or(server_entry_indent)
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("{servers_line_indent}{indent_unit}"));
                    reindent_json_value(server_entry, &entry_indent, &indent_unit, newline)?
                } else {
                    serde_json::to_string(server_entry)
                        .map_err(|e| format!("failed to serialize MCP config JSON: {e}"))?
                };
                let mut out = String::with_capacity(raw.len() + replacement.len());
                out.push_str(&raw[..wordx_entry.val_start]);
                out.push_str(&replacement);
                out.push_str(&raw[wordx_entry.val_end..]);
                out
            } else if let Some(last_server) = server_entries.last() {
                let insertion = if servers_is_multiline {
                    let entry_indent = server_entry_indent
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("{servers_line_indent}{indent_unit}"));
                    let formatted =
                        reindent_json_value(server_entry, &entry_indent, &indent_unit, newline)?;
                    format!(",{newline}{entry_indent}\"wordx\": {formatted}")
                } else {
                    let compact = serde_json::to_string(server_entry)
                        .map_err(|e| format!("failed to serialize MCP config JSON: {e}"))?;
                    format!(",\"wordx\":{compact}")
                };
                let mut out = String::with_capacity(raw.len() + insertion.len());
                out.push_str(&raw[..last_server.val_end]);
                out.push_str(&insertion);
                out.push_str(&raw[last_server.val_end..]);
                out
            } else {
                let replacement = if root_is_multiline || servers_is_multiline {
                    let wrapped = json!({ "wordx": server_entry });
                    reindent_json_value(&wrapped, servers_line_indent, &indent_unit, newline)?
                } else {
                    let compact = serde_json::to_string(&json!({ "wordx": server_entry }))
                        .map_err(|e| format!("failed to serialize MCP config JSON: {e}"))?;
                    compact
                };
                let mut out = String::with_capacity(raw.len() + replacement.len());
                out.push_str(&raw[..servers_entry.val_start]);
                out.push_str(&replacement);
                out.push_str(&raw[servers_entry.val_end..]);
                out
            }
        } else {
            // `mcpServers` was `null`; replace its value span with `{"wordx": ...}`.
            let indent_unit = detect_indent_unit(root_entry_indent, None);
            let wrapped = json!({ "wordx": server_entry });
            let replacement = if root_is_multiline {
                reindent_json_value(&wrapped, servers_line_indent, &indent_unit, newline)?
            } else {
                serde_json::to_string(&wrapped)
                    .map_err(|e| format!("failed to serialize MCP config JSON: {e}"))?
            };
            let mut out = String::with_capacity(raw.len() + replacement.len());
            out.push_str(&raw[..servers_entry.val_start]);
            out.push_str(&replacement);
            out.push_str(&raw[servers_entry.val_end..]);
            out
        }
    } else if let Some(last_root) = root_entries.last() {
        let indent_unit = detect_indent_unit(root_entry_indent, None);
        let wrapped = json!({ "wordx": server_entry });
        let insertion = if root_is_multiline {
            let entry_indent = root_entry_indent.unwrap_or(&indent_unit);
            let formatted = reindent_json_value(&wrapped, entry_indent, &indent_unit, newline)?;
            format!(",{newline}{entry_indent}\"mcpServers\": {formatted}")
        } else {
            let compact = serde_json::to_string(&wrapped)
                .map_err(|e| format!("failed to serialize MCP config JSON: {e}"))?;
            format!(",\"mcpServers\":{compact}")
        };
        let mut out = String::with_capacity(raw.len() + insertion.len());
        out.push_str(&raw[..last_root.val_end]);
        out.push_str(&insertion);
        out.push_str(&raw[last_root.val_end..]);
        out
    } else {
        let indent_unit = detect_indent_unit(root_entry_indent, None);
        let wrapped = json!({ "mcpServers": { "wordx": server_entry } });
        let replacement = reindent_json_value(&wrapped, root_close_indent, &indent_unit, newline)?;
        let mut out = String::with_capacity(raw.len() + replacement.len());
        out.push_str(&raw[..root_open]);
        out.push_str(&replacement);
        out.push_str(&raw[root_close + 1..]);
        out
    };

    let reparsed: Value = serde_json::from_str(&patched)
        .map_err(|e| format!("internal error: patched MCP config failed JSON validation: {e}"))?;
    if &reparsed != expected_root {
        return Err(
            "internal error: patched MCP config diverged from expected JSON structure".to_string(),
        );
    }
    Ok(patched)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum DiffOp<'a> {
    Equal(&'a str),
    Remove(&'a str),
    Add(&'a str),
}

fn build_unified_diff(path: &Path, old_text: &str, new_text: &str) -> String {
    let old_lines: Vec<&str> = old_text.lines().collect();
    let new_lines: Vec<&str> = new_text.lines().collect();
    let ops = compute_line_diff(&old_lines, &new_lines);

    let mut out = String::new();
    let display_path = output::escape_output_path(path);
    out.push_str(&format!("--- a/{display_path}\n+++ b/{display_path}\n"));

    let mut changed_indices = Vec::new();
    for (idx, op) in ops.iter().enumerate() {
        if !matches!(op, DiffOp::Equal(_)) {
            changed_indices.push(idx);
        }
    }
    if changed_indices.is_empty() {
        return out;
    }

    let mut hunk_ranges: Vec<(usize, usize)> = Vec::new();
    for idx in changed_indices {
        let start = idx.saturating_sub(DIFF_CONTEXT_LINES);
        let end = (idx + DIFF_CONTEXT_LINES + 1).min(ops.len());
        if let Some((_, prev_end)) = hunk_ranges.last_mut()
            && start <= *prev_end
        {
            *prev_end = (*prev_end).max(end);
        } else {
            hunk_ranges.push((start, end));
        }
    }

    for (start, end) in hunk_ranges {
        let mut old_line_no = 1usize;
        let mut new_line_no = 1usize;
        for op in &ops[..start] {
            match op {
                DiffOp::Equal(_) => {
                    old_line_no += 1;
                    new_line_no += 1;
                }
                DiffOp::Remove(_) => old_line_no += 1,
                DiffOp::Add(_) => new_line_no += 1,
            }
        }
        let mut old_count = 0usize;
        let mut new_count = 0usize;
        for op in &ops[start..end] {
            match op {
                DiffOp::Equal(_) => {
                    old_count += 1;
                    new_count += 1;
                }
                DiffOp::Remove(_) => old_count += 1,
                DiffOp::Add(_) => new_count += 1,
            }
        }
        let old_start = if old_count == 0 {
            old_line_no.saturating_sub(1)
        } else {
            old_line_no
        };
        let new_start = if new_count == 0 {
            new_line_no.saturating_sub(1)
        } else {
            new_line_no
        };
        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));
        for op in &ops[start..end] {
            match op {
                DiffOp::Equal(line) => {
                    out.push(' ');
                    out.push_str(line);
                    out.push('\n');
                }
                DiffOp::Remove(line) => {
                    out.push('-');
                    out.push_str(line);
                    out.push('\n');
                }
                DiffOp::Add(line) => {
                    out.push('+');
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
    }
    out
}

fn compute_line_diff<'a>(old_lines: &[&'a str], new_lines: &[&'a str]) -> Vec<DiffOp<'a>> {
    let m = old_lines.len();
    let n = new_lines.len();
    if m.saturating_mul(n) > MAX_LCS_CELLS {
        let mut ops = Vec::with_capacity(m + n);
        for &line in old_lines {
            ops.push(DiffOp::Remove(line));
        }
        for &line in new_lines {
            ops.push(DiffOp::Add(line));
        }
        return ops;
    }

    let stride = n + 1;
    let mut dp = vec![0u32; (m + 1) * stride];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i * stride + j] = if old_lines[i] == new_lines[j] {
                dp[(i + 1) * stride + (j + 1)] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
            };
        }
    }

    let mut ops = Vec::with_capacity(m + n);
    let mut i = 0usize;
    let mut j = 0usize;
    while i < m && j < n {
        if old_lines[i] == new_lines[j] {
            ops.push(DiffOp::Equal(old_lines[i]));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
            ops.push(DiffOp::Remove(old_lines[i]));
            i += 1;
        } else {
            ops.push(DiffOp::Add(new_lines[j]));
            j += 1;
        }
    }
    while i < m {
        ops.push(DiffOp::Remove(old_lines[i]));
        i += 1;
    }
    while j < n {
        ops.push(DiffOp::Add(new_lines[j]));
        j += 1;
    }
    ops
}

fn upsert_mcp_server_entry(
    existing_raw: Option<&str>,
    config_path: &Path,
    server_entry: Value,
    force: bool,
) -> Result<(String, &'static str), String> {
    let (mut root_obj, existed) = match existing_raw {
        Some(raw) => {
            let parsed: Value = serde_json::from_str(raw).map_err(|e| {
                format!(
                    "failed to parse existing MCP config at '{}': {e}",
                    config_path.display()
                )
            })?;
            match parsed {
                Value::Object(map) => (map, true),
                _ => {
                    return Err(format!(
                        "existing MCP config at '{}' must contain a top-level JSON object",
                        config_path.display()
                    ));
                }
            }
        }
        None => (Map::new(), false),
    };

    let servers_entry = root_obj
        .entry("mcpServers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if servers_entry.is_null() {
        *servers_entry = Value::Object(Map::new());
    }
    let servers_map = servers_entry.as_object_mut().ok_or_else(|| {
        format!(
            "existing 'mcpServers' field in '{}' must be a JSON object",
            config_path.display()
        )
    })?;

    if let Some(existing_wordx) = servers_map.get("wordx") {
        if existing_wordx == &server_entry {
            return Ok((existing_raw.unwrap_or_default().to_string(), "unchanged"));
        }
        if !force {
            return Err(format!(
                "refusing to overwrite existing different 'mcpServers.wordx' entry in '{}' without --force",
                config_path.display()
            ));
        }
    }

    servers_map.insert("wordx".to_string(), server_entry.clone());
    let expected_root = Value::Object(root_obj);

    if let Some(raw) = existing_raw {
        let patched = patch_existing_json_config(raw, &server_entry, &expected_root)?;
        return Ok((patched, "updated"));
    }

    let mut serialized = serde_json::to_string_pretty(&expected_root)
        .map_err(|e| format!("failed to serialize MCP config JSON: {e}"))?;
    serialized.push('\n');

    let status = if existed { "updated" } else { "created" };
    Ok((serialized, status))
}

/// Runs `wordx setup` with an explicit executable command string (used by CLI and tests).
pub fn execute_setup(opts: &SetupOptions, command: String) -> Result<SetupReport, String> {
    let config_path = match &opts.config_path {
        Some(path) => path.clone(),
        None => {
            let base = default_base_dir()?;
            default_config_path_from_base(opts.client, &base)
        }
    };
    let resolved_config_target = resolve_write_target(&config_path)?;

    if resolved_config_target.is_dir() {
        return Err(format!(
            "MCP config path '{}' is a directory, expected a JSON file path",
            config_path.display()
        ));
    }

    let skill_path = if opts.skip_skill {
        None
    } else {
        let dir = match &opts.skill_dir {
            Some(dir) => dir.clone(),
            None => {
                let base = default_base_dir()?;
                default_skill_dir_from_base(opts.client, &base)
            }
        };
        if dir.is_file() {
            return Err(format!(
                "skill directory '{}' is an existing file, expected a directory",
                dir.display()
            ));
        }
        Some(dir.join("SKILL.md"))
    };
    let resolved_skill_target = match &skill_path {
        Some(path) => Some(resolve_write_target(path)?),
        None => None,
    };

    let args = build_mcp_args(opts)?;
    let server_entry = json!({
        "command": command,
        "args": args,
    });

    let existing_raw = if resolved_config_target.exists() {
        let raw = wordx_span::read_text_file_bom_aware(&resolved_config_target).map_err(|e| {
            format!(
                "failed to read existing MCP config at '{}': {e}",
                config_path.display()
            )
        })?;
        Some(raw)
    } else {
        None
    };

    let (serialized_config, config_status) = upsert_mcp_server_entry(
        existing_raw.as_deref(),
        &config_path,
        server_entry.clone(),
        opts.force,
    )?;

    let skill_status = match (&skill_path, &resolved_skill_target) {
        (None, _) | (_, None) => "skipped",
        (Some(display_path), Some(resolved_path)) => {
            if resolved_path.is_dir() {
                return Err(format!(
                    "skill target path '{}' is a directory, expected a file path",
                    display_path.display()
                ));
            }
            if resolved_path.exists() {
                let existing = std::fs::read_to_string(resolved_path).map_err(|e| {
                    format!(
                        "failed to read existing skill at '{}': {e}",
                        display_path.display()
                    )
                })?;
                if existing == BUNDLED_SKILL_MD {
                    "unchanged"
                } else if !opts.force {
                    return Err(format!(
                        "refusing to overwrite modified skill file at '{}' without --force (or pass --skip-skill)",
                        display_path.display()
                    ));
                } else {
                    "updated"
                }
            } else {
                "created"
            }
        }
    };

    let config_diff = if opts.dry_run && config_status != "unchanged" {
        Some(build_unified_diff(
            &config_path,
            existing_raw.as_deref().unwrap_or(""),
            &serialized_config,
        ))
    } else {
        None
    };

    let mut config_backup_path = None;
    let mut skill_backup_path = None;

    if !opts.dry_run {
        if config_status != "unchanged" {
            if config_status == "updated" && !opts.no_backup {
                let original_bytes = std::fs::read(&resolved_config_target).map_err(|e| {
                    format!(
                        "failed to read existing MCP config for backup at '{}': {e}",
                        config_path.display()
                    )
                })?;
                let backup_path = setup_backup_path(&resolved_config_target);
                write_bytes_atomic(&backup_path, &original_bytes, false).map_err(|e| {
                    format!(
                        "failed to write MCP config backup at '{}': {e}",
                        backup_path.display()
                    )
                })?;
                config_backup_path = Some(backup_path);
            }
            write_bytes_atomic(&resolved_config_target, serialized_config.as_bytes(), false)
                .map_err(|e| {
                    format!(
                        "failed to write MCP config at '{}': {e}",
                        config_path.display()
                    )
                })?;
        }
        if let (Some(display_path), Some(resolved_path)) = (&skill_path, &resolved_skill_target)
            && skill_status != "unchanged"
        {
            if skill_status == "updated" && !opts.no_backup {
                let original_bytes = std::fs::read(resolved_path).map_err(|e| {
                    format!(
                        "failed to read existing skill file for backup at '{}': {e}",
                        display_path.display()
                    )
                })?;
                let backup_path = setup_backup_path(resolved_path);
                write_bytes_atomic(&backup_path, &original_bytes, false).map_err(|e| {
                    format!(
                        "failed to write skill backup at '{}': {e}",
                        backup_path.display()
                    )
                })?;
                skill_backup_path = Some(backup_path);
            }
            write_bytes_atomic(resolved_path, BUNDLED_SKILL_MD.as_bytes(), false).map_err(|e| {
                format!(
                    "failed to write skill file at '{}': {e}",
                    display_path.display()
                )
            })?;
        }
    }

    Ok(SetupReport {
        ok: true,
        client: opts.client,
        dry_run: opts.dry_run,
        config_path,
        config_status: config_status.to_string(),
        config_backup_path,
        config_diff,
        server_entry,
        skill_path,
        skill_status: skill_status.to_string(),
        skill_backup_path,
    })
}

/// Entrypoint for `wordx setup`.
pub fn cmd_setup(opts: SetupOptions) -> Result<(), String> {
    let report = execute_setup(&opts, resolve_wordx_command())?;
    if opts.json {
        let json_text = serde_json::to_string_pretty(&report)
            .map_err(|e| format!("failed to serialize setup report: {e}"))?;
        output::write_stdout_line(&json_text)
            .map(|_| ())
            .map_err(|e| format!("failed writing setup output: {e}"))?;
    } else {
        let prefix = if report.dry_run { "[dry-run] " } else { "" };
        let mut lines = vec![
            format!(
                "{prefix}wordx setup ({}) — config {} at {}",
                report.client.as_str(),
                report.config_status,
                output::escape_output_path(&report.config_path)
            ),
            format!(
                "  mcpServers.wordx: {}",
                output::escape_terminal_text(&report.server_entry.to_string())
            ),
        ];
        if let Some(backup) = &report.config_backup_path {
            lines.push(format!(
                "  config backup: {}",
                output::escape_output_path(backup)
            ));
        }
        match &report.skill_path {
            Some(path) => lines.push(format!(
                "  skill ({}): {}",
                report.skill_status,
                output::escape_output_path(path)
            )),
            None => lines.push("  skill: skipped (--skip-skill)".to_string()),
        }
        if let Some(backup) = &report.skill_backup_path {
            lines.push(format!(
                "  skill backup: {}",
                output::escape_output_path(backup)
            ));
        }
        if let Some(diff) = &report.config_diff {
            lines.push("  config diff:".to_string());
            for diff_line in diff.lines() {
                lines.push(format!("    {}", output::escape_terminal_text(diff_line)));
            }
        }
        output::write_stdout_line(&lines.join("\n"))
            .map(|_| ())
            .map_err(|e| format!("failed writing setup output: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TempDirGuard;

    fn base_opts(client: SetupClient, config_path: PathBuf, skill_dir: PathBuf) -> SetupOptions {
        SetupOptions {
            client,
            config_path: Some(config_path),
            skill_dir: Some(skill_dir),
            skip_skill: false,
            force: false,
            no_backup: false,
            dry_run: false,
            json: false,
            allow_dirs: Vec::new(),
            allow_read_dirs: Vec::new(),
            allow_write_dirs: Vec::new(),
            read_only: false,
            author: None,
            toolsets: Vec::new(),
            untrusted_fence: false,
            no_overwrite: false,
        }
    }

    #[test]
    fn creates_fresh_config_and_installs_bundled_skill() {
        let dir = TempDirGuard::create_unique("wordx_setup_fresh");
        let cfg_path = dir.path().join("nested").join("mcp.json");
        let skill_dir = dir.path().join("skills").join("wordx");
        let opts = base_opts(SetupClient::Cursor, cfg_path.clone(), skill_dir.clone());

        let report = execute_setup(&opts, "/usr/local/bin/wordx".to_string()).unwrap();
        assert!(report.ok);
        assert_eq!(report.client, SetupClient::Cursor);
        assert!(!report.dry_run);
        assert_eq!(report.config_status, "created");
        assert_eq!(report.config_backup_path, None);
        assert_eq!(report.config_diff, None);
        assert_eq!(report.skill_status, "created");
        assert_eq!(report.skill_backup_path, None);
        assert_eq!(report.skill_path, Some(skill_dir.join("SKILL.md")));

        let parsed: Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(
            parsed["mcpServers"]["wordx"]["command"],
            "/usr/local/bin/wordx"
        );
        assert_eq!(parsed["mcpServers"]["wordx"]["args"], json!(["mcp"]));

        let installed_skill = std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
        assert_eq!(installed_skill, BUNDLED_SKILL_MD);
        assert!(installed_skill.contains("name: wordx"));

        // Second identical run is idempotent and reports unchanged without writing backups.
        let repeat = execute_setup(&opts, "/usr/local/bin/wordx".to_string()).unwrap();
        assert_eq!(repeat.config_status, "unchanged");
        assert_eq!(repeat.config_backup_path, None);
        assert_eq!(repeat.skill_status, "unchanged");
        assert_eq!(repeat.skill_backup_path, None);
    }

    #[test]
    fn merges_preserving_unrelated_servers_key_order_formatting_and_writes_backup() {
        let dir = TempDirGuard::create_unique("wordx_setup_merge_preserve");
        let cfg_path = dir.path().join("claude.json");
        let skill_dir = dir.path().join("skills").join("wordx");

        let original = concat!(
            "{\n",
            "    \"zeta\": true,\n",
            "    \"alpha\": \"keep-first-order\",\n",
            "    \"mcpServers\": {\n",
            "        \"z-filesystem\": {\n",
            "            \"command\": \"npx\",\n",
            "            \"args\": [\"-y\", \"@modelcontextprotocol/server-filesystem\", \"/tmp\"]\n",
            "        },\n",
            "        \"a-postgres\": {\n",
            "            \"command\": \"uvx\",\n",
            "            \"args\": [\"mcp-server-postgres\"],\n",
            "            \"env\": { \"PGHOST\": \"localhost\" }\n",
            "        }\n",
            "    },\n",
            "    \"trailingFlag\": 42\n",
            "}\n"
        );
        std::fs::write(&cfg_path, original).unwrap();

        let mut opts = base_opts(SetupClient::ClaudeCode, cfg_path.clone(), skill_dir);
        opts.allow_read_dirs = vec![PathBuf::from("/refs")];
        opts.allow_write_dirs = vec![PathBuf::from("/manuscripts")];
        opts.author = Some("Reviewer Name".to_string());
        opts.toolsets = vec!["core".to_string(), "cite".to_string(), "review".to_string()];
        opts.read_only = true;
        opts.untrusted_fence = true;
        opts.no_overwrite = true;

        let report = execute_setup(&opts, "wordx".to_string()).unwrap();
        assert_eq!(report.config_status, "updated");

        let expected_backup = dir.path().join("claude.backup_session.json");
        assert_eq!(report.config_backup_path, Some(expected_backup.clone()));
        assert_eq!(std::fs::read_to_string(&expected_backup).unwrap(), original);

        let updated = std::fs::read_to_string(&cfg_path).unwrap();
        // Top-level key order and unrelated server order + formatting are preserved verbatim.
        let pos_zeta = updated.find("\"zeta\"").unwrap();
        let pos_alpha = updated.find("\"alpha\"").unwrap();
        let pos_servers = updated.find("\"mcpServers\"").unwrap();
        let pos_trailing = updated.find("\"trailingFlag\"").unwrap();
        assert!(pos_zeta < pos_alpha && pos_alpha < pos_servers && pos_servers < pos_trailing);

        let pos_z_fs = updated.find("\"z-filesystem\"").unwrap();
        let pos_a_pg = updated.find("\"a-postgres\"").unwrap();
        let pos_wordx = updated.find("\"wordx\"").unwrap();
        assert!(pos_z_fs < pos_a_pg && pos_a_pg < pos_wordx);
        assert!(updated.contains("    \"zeta\": true,"));
        assert!(updated.contains("            \"env\": { \"PGHOST\": \"localhost\" }"));
        assert!(updated.contains("        \"wordx\": {\n            \"args\": ["));
        assert!(updated.contains("            \"command\": \"wordx\""));

        let parsed: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(parsed["zeta"], true);
        assert_eq!(parsed["alpha"], "keep-first-order");
        assert_eq!(parsed["trailingFlag"], 42);
        assert_eq!(parsed["mcpServers"]["z-filesystem"]["command"], "npx");
        assert_eq!(parsed["mcpServers"]["a-postgres"]["command"], "uvx");
        assert_eq!(
            parsed["mcpServers"]["a-postgres"]["env"]["PGHOST"],
            "localhost"
        );
        assert_eq!(parsed["mcpServers"]["wordx"]["command"], "wordx");
        assert_eq!(
            parsed["mcpServers"]["wordx"]["args"],
            json!([
                "mcp",
                "--allow-read-dir",
                "/refs",
                "--allow-write-dir",
                "/manuscripts",
                "--read-only",
                "--author",
                "Reviewer Name",
                "--toolset",
                "core,cite,review",
                "--untrusted-fence",
                "--no-overwrite"
            ])
        );
    }

    #[test]
    fn refuses_conflict_on_existing_wordx_entry_unless_force_and_rolls_single_backup() {
        let dir = TempDirGuard::create_unique("wordx_setup_conflict_config");
        let cfg_path = dir.path().join("mcp.json");
        let skill_dir = dir.path().join("skills").join("wordx");

        let original = concat!(
            "{\n",
            "  \"mcpServers\": {\n",
            "    \"wordx\": {\n",
            "      \"command\": \"old-wordx\",\n",
            "      \"args\": [\"mcp\", \"--read-only\"]\n",
            "    },\n",
            "    \"other\": {\n",
            "      \"command\": \"npx\",\n",
            "      \"args\": [\"-y\", \"other-server\"]\n",
            "    }\n",
            "  }\n",
            "}\n"
        );
        std::fs::write(&cfg_path, original).unwrap();

        // Even with --no-overwrite (which only forwards into server args), replacing a different
        // mcpServers.wordx entry must be refused without --force.
        let mut opts = base_opts(SetupClient::Cursor, cfg_path.clone(), skill_dir.clone());
        opts.no_overwrite = true;
        let err = execute_setup(&opts, "new-wordx".to_string()).unwrap_err();
        assert!(err.contains("mcpServers.wordx"), "{err}");
        assert!(err.contains("--force"), "{err}");
        assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), original);
        assert!(!dir.path().join("mcp.backup_session.json").exists());
        assert!(!skill_dir.join("SKILL.md").exists());

        // Passing --force replaces mcpServers.wordx in place, preserves unrelated server order,
        // and writes the single rolling backup.
        opts.force = true;
        let report = execute_setup(&opts, "new-wordx".to_string()).unwrap();
        assert_eq!(report.config_status, "updated");
        let backup_path = dir.path().join("mcp.backup_session.json");
        assert_eq!(report.config_backup_path, Some(backup_path.clone()));
        assert_eq!(std::fs::read_to_string(&backup_path).unwrap(), original);

        let after_first = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(after_first.find("\"wordx\"").unwrap() < after_first.find("\"other\"").unwrap());
        let parsed: Value = serde_json::from_str(&after_first).unwrap();
        assert_eq!(parsed["mcpServers"]["wordx"]["command"], "new-wordx");
        assert_eq!(parsed["mcpServers"]["other"]["command"], "npx");

        // Second forced update overwrites the same single rolling backup (no backup proliferation).
        let report2 = execute_setup(&opts, "third-wordx".to_string()).unwrap();
        assert_eq!(report2.config_backup_path, Some(backup_path.clone()));
        assert_eq!(std::fs::read_to_string(&backup_path).unwrap(), after_first);
        let backup_files: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains("backup_session"))
            .collect();
        assert_eq!(backup_files.len(), 1);
    }

    #[test]
    fn refuses_conflict_on_user_edited_skill_md_unless_force() {
        let dir = TempDirGuard::create_unique("wordx_setup_conflict_skill");
        let cfg_path = dir.path().join("mcp.json");
        let skill_dir = dir.path().join("skills").join("wordx");
        std::fs::create_dir_all(&skill_dir).unwrap();
        let skill_file = skill_dir.join("SKILL.md");
        let custom_skill = "# My customized local wordx skill\n";
        std::fs::write(&skill_file, custom_skill).unwrap();

        // Without --force, setup refuses and does NOT write the config file either.
        let mut opts = base_opts(SetupClient::Cursor, cfg_path.clone(), skill_dir.clone());
        let err = execute_setup(&opts, "wordx".to_string()).unwrap_err();
        assert!(err.contains("modified skill file"), "{err}");
        assert!(err.contains("--force"), "{err}");
        assert!(!cfg_path.exists());
        assert_eq!(std::fs::read_to_string(&skill_file).unwrap(), custom_skill);
        assert!(!skill_dir.join("SKILL.backup_session.md").exists());

        // With --force, setup backs up the user-edited SKILL.md and installs the bundled one.
        opts.force = true;
        let report = execute_setup(&opts, "wordx".to_string()).unwrap();
        assert_eq!(report.config_status, "created");
        assert_eq!(report.skill_status, "updated");
        let expected_skill_backup = skill_dir.join("SKILL.backup_session.md");
        assert_eq!(
            report.skill_backup_path,
            Some(expected_skill_backup.clone())
        );
        assert_eq!(
            std::fs::read_to_string(&expected_skill_backup).unwrap(),
            custom_skill
        );
        assert_eq!(
            std::fs::read_to_string(&skill_file).unwrap(),
            BUNDLED_SKILL_MD
        );
    }

    #[test]
    fn no_backup_flag_suppresses_rolling_backup_creation() {
        let dir = TempDirGuard::create_unique("wordx_setup_no_backup");
        let cfg_path = dir.path().join("mcp.json");
        let skill_dir = dir.path().join("skills").join("wordx");
        std::fs::write(&cfg_path, "{\n  \"theme\": \"dark\"\n}\n").unwrap();

        let mut opts = base_opts(SetupClient::Cursor, cfg_path.clone(), skill_dir);
        opts.no_backup = true;
        let report = execute_setup(&opts, "wordx".to_string()).unwrap();
        assert_eq!(report.config_status, "updated");
        assert_eq!(report.config_backup_path, None);
        assert!(!dir.path().join("mcp.backup_session.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn preserves_symlinked_config_and_skill_targets() {
        use std::os::unix::fs::symlink;

        let dir = TempDirGuard::create_unique("wordx_setup_symlink");
        let dotfiles = dir.path().join("dotfiles");
        std::fs::create_dir_all(&dotfiles).unwrap();

        let real_cfg = dotfiles.join("claude.json");
        let initial_cfg =
            "{\n  \"mcpServers\": {\n    \"keep\": { \"command\": \"npx\" }\n  }\n}\n";
        std::fs::write(&real_cfg, initial_cfg).unwrap();

        let link_cfg = dir.path().join(".claude.json");
        symlink(Path::new("dotfiles").join("claude.json"), &link_cfg).unwrap();

        let skill_dir = dir.path().join("skills").join("wordx");
        std::fs::create_dir_all(&skill_dir).unwrap();
        let real_skill = dotfiles.join("SKILL.md");
        std::fs::write(&real_skill, "# Custom symlinked skill\n").unwrap();
        let link_skill = skill_dir.join("SKILL.md");
        symlink(&real_skill, &link_skill).unwrap();

        let mut opts = base_opts(SetupClient::ClaudeCode, link_cfg.clone(), skill_dir);
        opts.force = true;

        let report = execute_setup(&opts, "wordx".to_string()).unwrap();
        assert_eq!(report.config_status, "updated");
        assert_eq!(report.skill_status, "updated");

        // Both symlinks must remain symlinks rather than being replaced by regular files.
        assert!(
            std::fs::symlink_metadata(&link_cfg)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            std::fs::symlink_metadata(&link_skill)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        // The underlying target files were updated and backed up alongside their real targets.
        let updated_real: Value =
            serde_json::from_str(&std::fs::read_to_string(&real_cfg).unwrap()).unwrap();
        assert_eq!(updated_real["mcpServers"]["keep"]["command"], "npx");
        assert_eq!(updated_real["mcpServers"]["wordx"]["command"], "wordx");
        assert_eq!(
            std::fs::read_to_string(dotfiles.join("claude.backup_session.json")).unwrap(),
            initial_cfg
        );
        assert_eq!(
            std::fs::read_to_string(&real_skill).unwrap(),
            BUNDLED_SKILL_MD
        );
        assert_eq!(
            std::fs::read_to_string(dotfiles.join("SKILL.backup_session.md")).unwrap(),
            "# Custom symlinked skill\n"
        );
    }

    #[test]
    fn rejects_malformed_and_non_object_json_without_overwriting() {
        let dir = TempDirGuard::create_unique("wordx_setup_invalid_json");
        let skill_dir = dir.path().join("skills").join("wordx");

        let bad_syntax = dir.path().join("bad_syntax.json");
        std::fs::write(&bad_syntax, "{not valid json").unwrap();
        let opts = base_opts(SetupClient::Cursor, bad_syntax.clone(), skill_dir.clone());
        let err = execute_setup(&opts, "wordx".to_string()).unwrap_err();
        assert!(err.contains("failed to parse existing MCP config"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&bad_syntax).unwrap(),
            "{not valid json"
        );
        assert!(!skill_dir.join("SKILL.md").exists());

        let array_root = dir.path().join("array_root.json");
        std::fs::write(&array_root, "[1, 2, 3]").unwrap();
        let opts_arr = base_opts(SetupClient::Cursor, array_root.clone(), skill_dir.clone());
        let err_arr = execute_setup(&opts_arr, "wordx".to_string()).unwrap_err();
        assert!(err_arr.contains("top-level JSON object"), "{err_arr}");
        assert_eq!(std::fs::read_to_string(&array_root).unwrap(), "[1, 2, 3]");

        let bad_servers = dir.path().join("bad_servers.json");
        std::fs::write(&bad_servers, r#"{"mcpServers": ["unexpected"]}"#).unwrap();
        let opts_srv = base_opts(SetupClient::Cursor, bad_servers.clone(), skill_dir);
        let err_srv = execute_setup(&opts_srv, "wordx".to_string()).unwrap_err();
        assert!(err_srv.contains("'mcpServers'"), "{err_srv}");
        assert_eq!(
            std::fs::read_to_string(&bad_servers).unwrap(),
            r#"{"mcpServers": ["unexpected"]}"#
        );
    }

    #[test]
    fn dry_run_emits_unified_diff_and_leaves_filesystem_untouched() {
        let dir = TempDirGuard::create_unique("wordx_setup_dry_run");
        let cfg_path = dir.path().join("nested").join("mcp_config.json");
        let skill_dir = dir.path().join("skills").join("wordx");

        let mut opts = base_opts(
            SetupClient::Antigravity,
            cfg_path.clone(),
            skill_dir.clone(),
        );
        opts.dry_run = true;
        opts.allow_dirs = vec![PathBuf::from("/workspace")];

        let report = execute_setup(&opts, "wordx".to_string()).unwrap();
        assert!(report.ok);
        assert!(report.dry_run);
        assert_eq!(report.config_status, "created");
        assert_eq!(report.skill_status, "created");
        assert_eq!(
            report.server_entry["args"],
            json!(["mcp", "--allow-dir", "/workspace"])
        );
        let diff = report.config_diff.as_deref().unwrap();
        assert!(diff.contains("+++ b/"), "{diff}");
        assert!(
            diff.contains("+\"wordx\"") || diff.contains("+    \"wordx\""),
            "{diff}"
        );
        assert!(!cfg_path.exists());
        assert!(!skill_dir.exists());
    }

    #[test]
    fn skip_skill_omits_skill_installation() {
        let dir = TempDirGuard::create_unique("wordx_setup_skip_skill");
        let cfg_path = dir.path().join("claude_desktop_config.json");
        let skill_dir = dir.path().join("skills").join("wordx");

        let mut opts = base_opts(
            SetupClient::ClaudeDesktop,
            cfg_path.clone(),
            skill_dir.clone(),
        );
        opts.skip_skill = true;

        let report = execute_setup(&opts, "wordx".to_string()).unwrap();
        assert_eq!(report.config_status, "created");
        assert_eq!(report.skill_status, "skipped");
        assert_eq!(report.skill_path, None);
        assert!(cfg_path.exists());
        assert!(!skill_dir.exists());
    }

    #[test]
    fn rejects_unknown_toolset_name() {
        let dir = TempDirGuard::create_unique("wordx_setup_bad_toolset");
        let cfg_path = dir.path().join("mcp.json");
        let skill_dir = dir.path().join("skills").join("wordx");

        let mut opts = base_opts(SetupClient::Cursor, cfg_path, skill_dir);
        opts.toolsets = vec!["core".to_string(), "nonexistent".to_string()];

        let err = execute_setup(&opts, "wordx".to_string()).unwrap_err();
        assert!(err.contains("unknown MCP toolset 'nonexistent'"), "{err}");
    }

    #[test]
    fn resolves_default_paths_for_all_clients() {
        let base = Path::new("/synthetic/home");
        for client in [
            SetupClient::ClaudeCode,
            SetupClient::Cursor,
            SetupClient::Antigravity,
            SetupClient::ClaudeDesktop,
        ] {
            let cfg = default_config_path_from_base(client, base);
            let skill = default_skill_dir_from_base(client, base);
            assert!(cfg.starts_with(base));
            assert!(skill.starts_with(base));
            assert_eq!(cfg.extension().and_then(|e| e.to_str()), Some("json"));
            assert_eq!(skill.file_name().and_then(|n| n.to_str()), Some("wordx"));
        }
    }
}
