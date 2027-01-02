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
    pub server_entry: Value,
    pub skill_path: Option<PathBuf>,
    pub skill_status: String,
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

fn upsert_mcp_server_entry(
    existing_raw: Option<&str>,
    config_path: &Path,
    server_entry: Value,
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

    let unchanged = existed && servers_map.get("wordx") == Some(&server_entry);
    servers_map.insert("wordx".to_string(), server_entry);

    let mut serialized = serde_json::to_string_pretty(&Value::Object(root_obj))
        .map_err(|e| format!("failed to serialize MCP config JSON: {e}"))?;
    serialized.push('\n');

    let status = if !existed {
        "created"
    } else if unchanged {
        "unchanged"
    } else {
        "updated"
    };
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

    if config_path.is_dir() {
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

    let args = build_mcp_args(opts)?;
    let server_entry = json!({
        "command": command,
        "args": args,
    });

    let existing_raw = if config_path.exists() {
        let raw = wordx_span::read_text_file_bom_aware(&config_path).map_err(|e| {
            format!(
                "failed to read existing MCP config at '{}': {e}",
                config_path.display()
            )
        })?;
        Some(raw)
    } else {
        None
    };

    let (serialized_config, config_status) =
        upsert_mcp_server_entry(existing_raw.as_deref(), &config_path, server_entry.clone())?;

    let skill_status = match &skill_path {
        None => "skipped",
        Some(path) => {
            if path.is_dir() {
                return Err(format!(
                    "skill target path '{}' is a directory, expected a file path",
                    path.display()
                ));
            }
            if path.exists() {
                let existing = std::fs::read_to_string(path).map_err(|e| {
                    format!("failed to read existing skill at '{}': {e}", path.display())
                })?;
                if existing == BUNDLED_SKILL_MD {
                    "unchanged"
                } else {
                    "updated"
                }
            } else {
                "created"
            }
        }
    };

    if !opts.dry_run {
        if config_status != "unchanged" {
            write_bytes_atomic(&config_path, serialized_config.as_bytes(), false).map_err(|e| {
                format!(
                    "failed to write MCP config at '{}': {e}",
                    config_path.display()
                )
            })?;
        }
        if let Some(path) = &skill_path
            && skill_status != "unchanged"
        {
            write_bytes_atomic(path, BUNDLED_SKILL_MD.as_bytes(), false)
                .map_err(|e| format!("failed to write skill file at '{}': {e}", path.display()))?;
        }
    }

    Ok(SetupReport {
        ok: true,
        client: opts.client,
        dry_run: opts.dry_run,
        config_path,
        config_status: config_status.to_string(),
        server_entry,
        skill_path,
        skill_status: skill_status.to_string(),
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
        match &report.skill_path {
            Some(path) => lines.push(format!(
                "  skill ({}): {}",
                report.skill_status,
                output::escape_output_path(path)
            )),
            None => lines.push("  skill: skipped (--skip-skill)".to_string()),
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
        assert_eq!(report.skill_status, "created");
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

        // Second identical run is idempotent and reports unchanged.
        let repeat = execute_setup(&opts, "/usr/local/bin/wordx".to_string()).unwrap();
        assert_eq!(repeat.config_status, "unchanged");
        assert_eq!(repeat.skill_status, "unchanged");
    }

    #[test]
    fn merges_non_destructively_preserving_other_servers_and_top_level_keys() {
        let dir = TempDirGuard::create_unique("wordx_setup_merge");
        let cfg_path = dir.path().join("claude.json");
        let skill_dir = dir.path().join("skills").join("wordx");

        let initial = json!({
            "theme": "dark",
            "mcpServers": {
                "filesystem": {
                    "command": "npx",
                    "args": ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"]
                },
                "wordx": {
                    "command": "old-wordx",
                    "args": ["mcp"]
                }
            }
        });
        std::fs::write(&cfg_path, serde_json::to_string_pretty(&initial).unwrap()).unwrap();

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

        let parsed: Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(parsed["theme"], "dark");
        assert_eq!(parsed["mcpServers"]["filesystem"]["command"], "npx");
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
    fn dry_run_leaves_filesystem_untouched() {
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
