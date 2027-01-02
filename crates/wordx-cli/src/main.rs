mod batch;
mod cite_cmds;
mod commands;
mod config;
mod doc_cmds;
mod edit_cmds;
mod figure_cmds;
mod format_cmds;
mod help;
mod mcp;
mod output;
mod protect_cmds;
mod review_cmds;
mod setup_cmds;
mod table_cmds;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use cite_cmds::{
    CiteSwitchStyleOptions, cmd_cite_audit_in_library_with_options, cmd_cite_bib_init,
    cmd_cite_db_info_with_opts, cmd_cite_edit_in_library_with_opts, cmd_cite_export_bib,
    cmd_cite_import_with_opts, cmd_cite_inject_with_bbt_and_library, cmd_cite_list_libraries,
    cmd_cite_merge, cmd_cite_prefs_get, cmd_cite_prefs_set, cmd_cite_relink, cmd_cite_remove,
    cmd_cite_repair_with_options, cmd_cite_search_with_bbt_and_library, cmd_cite_styles_fetch,
    cmd_cite_styles_info, cmd_cite_styles_install, cmd_cite_styles_list, cmd_cite_styles_remove,
    cmd_cite_styles_search, cmd_cite_styles_search_remote, cmd_cite_switch_style,
    cmd_cite_sync_itemdata, cmd_cite_sync_preview_with_csl, cmd_cite_unformat_endnote,
    cmd_cite_upgrade_temp_in_library, parse_citation_mode,
};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use clap_complete::{Shell, generate};
use commands::{
    CommitOptions, EXIT_OK, EXIT_RUNTIME_ERROR, EXIT_USAGE_ERROR, FailOn, ReadFormat,
    ReadSliceOptions, ReadView, classify_error_exit_code, cmd_check_dir, cmd_cite_list,
    cmd_cite_unlink_with_opts, cmd_comments_list, cmd_doctor, cmd_inspect, cmd_lint_with_scope,
    cmd_locate_with_scope_and_bridge, cmd_math_render_with_mode, cmd_merge, cmd_new_full,
    cmd_outline, cmd_read_with_scope, cmd_stats_with_opts, cmd_template_fill, cmd_template_inspect,
    cmd_textbox_list, cmd_textbox_read, cmd_textbox_replace_text, cmd_undo, cmd_validate,
    cmd_validate_with_opts,
};
use config::WordxConfig;
use doc_cmds::{
    SanitizeOptions, SanitizeSecurityOptions, cmd_bookmark_add, cmd_bookmark_delete,
    cmd_bookmark_list, cmd_chart_inspect, cmd_chart_list, cmd_chart_update_data,
    cmd_export_md_with_opts, cmd_export_pages, cmd_export_pdf, cmd_footnote_add,
    cmd_footnote_convert, cmd_footnote_delete, cmd_footnote_list, cmd_footnote_props, cmd_link_add,
    cmd_link_check, cmd_link_list, cmd_link_update, cmd_list_add, cmd_list_ls, cmd_list_restart,
    cmd_math_delete, cmd_math_insert_numbered, cmd_math_list, cmd_math_replace, cmd_meta_get,
    cmd_meta_set, cmd_sanitize_with_options, cmd_sdt_get, cmd_sdt_list, cmd_sdt_set, cmd_split,
    cmd_style_import, cmd_sync_fields, cmd_sync_frontmatter, parse_custom_kv_args,
};
use edit_cmds::{
    cmd_comments_add, cmd_comments_delete, cmd_comments_strip, cmd_edit_append_md, cmd_edit_delete,
    cmd_edit_insert, cmd_edit_replace_with_opts, cmd_edit_split_para, cmd_review_accept_all,
    cmd_review_accept_all_with_part, cmd_review_stats, cmd_search_with_scope, cmd_table_append_row,
    cmd_table_checkbox, cmd_table_list, cmd_table_read, cmd_table_set_cell,
};
use figure_cmds::{
    XrefLinkCmdOptions, XrefReorderCmdOptions, XrefSyncCmdOptions, cmd_figure_audit_with_opts,
    cmd_figure_insert_with_opts, cmd_figure_link, cmd_figure_list, cmd_figure_props,
    cmd_figure_renumber, cmd_figure_reorder, cmd_figure_replace, cmd_figure_sync, cmd_xref_list,
    cmd_xref_sync,
};
use format_cmds::{
    FormatBibStyleOptions, FormatTocOptions, cmd_format_bib_style, cmd_format_break,
    cmd_format_clean_outline, cmd_format_clear_with_scope, cmd_format_compat, cmd_format_fonts,
    cmd_format_fonts_clean, cmd_format_inspect_with_scope, cmd_format_landscape,
    cmd_format_math_with_scope, cmd_format_page_border, cmd_format_page_break, cmd_format_page_num,
    cmd_format_page_with_track, cmd_format_para_with_scope_and_track, cmd_format_preset_with_track,
    cmd_format_sections, cmd_format_style_set_with_opts, cmd_format_styles,
    cmd_format_text_with_scope_and_track, cmd_format_toc_styles, cmd_format_toc_with_opts,
    cmd_format_watermark, cmd_header_footer_list, cmd_header_footer_set, cmd_header_footer_unlink,
};
use protect_cmds::{cmd_protect_clear, cmd_protect_get, cmd_protect_set};
use review_cmds::{
    cmd_comments_export, cmd_comments_resolve, cmd_diff, cmd_review_accept,
    cmd_review_accept_with_part, cmd_review_export_clean, cmd_review_list_with_scope,
    cmd_review_merge_feedback, cmd_review_reject, cmd_review_reject_all,
    cmd_review_reject_with_part, cmd_review_summary, cmd_review_summary_with_part,
};
use table_cmds::{
    cmd_eq_link, cmd_eq_sync, cmd_table_convert_to_text, cmd_table_delete_row_tracked,
    cmd_table_export, cmd_table_from_csv, cmd_table_insert_row, cmd_table_link, cmd_table_merge,
    cmd_table_props_with_track, cmd_table_reorder, cmd_table_set_formula, cmd_table_split,
    cmd_table_style_with_track, cmd_table_sync, cmd_table_widths,
};
use wordx_cite::{CitationAuditOptions, ZoteroSearchFilter};
use wordx_review::{FormatTrackOptions, HeaderFooterSlot, ScopeQuery, StatsFilterOptions};

use crate::batch::cmd_batch;
use crate::commands::ProfileArg;

#[derive(Parser)]
#[command(
    name = "wordx",
    version,
    about = "Surgical Rust CLI for Word (.docx) manuscripts, citations, and math",
    after_help = "Exit codes:\n  0  Success\n  1  Runtime, I/O, or config.toml error\n  2  Validation, lint threshold, or --check-only parity failure\n  3  --if-match SHA-256 conflict\n  4  CLI usage or argument parse error"
)]
struct Cli {
    /// Print unified paragraph/XML diff preview on stdout (or stderr with --json) before committing or during --dry-run
    #[arg(long, global = true)]
    diff: bool,
    /// Disable creating/updating the single rolling *.backup_session.docx backup for this write
    #[arg(long, global = true)]
    no_backup: bool,
    /// Ignore user config.toml and run with built-in default settings
    #[arg(long, global = true)]
    ignore_config: bool,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CompletionShell {
    Bash,
    Zsh,
    Fish,
    Powershell,
}

impl From<CompletionShell> for Shell {
    fn from(s: CompletionShell) -> Self {
        match s {
            CompletionShell::Bash => Shell::Bash,
            CompletionShell::Zsh => Shell::Zsh,
            CompletionShell::Fish => Shell::Fish,
            CompletionShell::Powershell => Shell::PowerShell,
        }
    }
}

/// Shared write-commit flags (`-o/--output`, `--dry-run`, `--word-sync`, `--if-match`;
/// `--diff` and `--no-backup` are accepted globally across all subcommands).
#[derive(Debug, Clone, Default, Args)]
struct CommitArgs {
    /// Write modified .docx to a separate output path instead of overwriting the input file
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Simulate edits and emit the report without writing any changes to disk
    #[arg(long)]
    dry_run: bool,
    /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
    #[arg(long)]
    word_sync: bool,
    /// Require the destination file's current SHA-256 hex digest to match before writing
    #[arg(long)]
    if_match: Option<String>,
}

/// Shared Track Changes flags (`--track` and `--author`).
#[derive(Debug, Clone, Default, Args)]
struct TrackArgs {
    /// Emit Word Track Changes (<w:ins> / <w:del> / <w:*PrChange>) instead of silent edits
    #[arg(long)]
    track: bool,
    /// Author name recorded on Track Changes elements (defaults to configured wordx author)
    #[arg(long)]
    author: Option<String>,
}

impl TrackArgs {
    fn to_format_track(&self, default_author: &str) -> Option<FormatTrackOptions> {
        self.track
            .then(|| FormatTrackOptions::new(self.author.as_deref().unwrap_or(default_author)))
    }
}

/// Shared arguments for `figure sync` and `table sync`.
#[derive(Debug, Clone, Args)]
struct XrefSyncArgs {
    /// Path to `.docx` file
    file: PathBuf,
    /// Numbering scope (`main`, `extended_data`, or `supplementary`)
    #[arg(long, default_value = "main")]
    scope: String,
    /// Numbering mode (`auto`, `flat`, or `chapter`)
    #[arg(long)]
    numbering: Option<String>,
    /// Explicit chapter prefix for chapter-style numbering (e.g. `1` or `2`)
    #[arg(long)]
    chapter: Option<String>,
    /// Custom caption label prefix(es) (comma-separated, e.g. `Fig.,图` or `Table,表`)
    #[arg(long)]
    label: Option<String>,
    /// Sibling `.docx` files whose cross-references should also be synced
    #[arg(long = "cross-docs", num_args = 1..)]
    cross_docs: Vec<PathBuf>,
    #[command(flatten)]
    track_args: TrackArgs,
    #[command(flatten)]
    commit: CommitArgs,
    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

impl XrefSyncArgs {
    fn to_cmd_opts<'a>(&'a self, cfg: &'a WordxConfig) -> XrefSyncCmdOptions<'a> {
        XrefSyncCmdOptions {
            output: self.commit.output.as_deref(),
            scope: &self.scope,
            numbering: self.numbering.as_deref(),
            chapter: self.chapter.as_deref(),
            custom_label: self.label.as_deref(),
            cross_docs: &self.cross_docs,
            track: self.track_args.track,
            author: self.track_args.author.as_deref().unwrap_or(&cfg.author),
            json_out: self.json,
        }
    }
}

/// Shared arguments for `figure reorder` and `table reorder`.
#[derive(Debug, Clone, Args)]
struct XrefReorderArgs {
    #[command(flatten)]
    sync: XrefSyncArgs,
    /// New 1-based sequence permutation (comma-separated, e.g. `2,1,3`)
    #[arg(long)]
    order: Option<String>,
    /// 1-based number(s) or range to delete (e.g. `4` or `1-2`)
    #[arg(long)]
    delete: Option<String>,
}

impl XrefReorderArgs {
    fn to_cmd_opts<'a>(&'a self, cfg: &'a WordxConfig) -> XrefReorderCmdOptions<'a> {
        XrefReorderCmdOptions {
            sync: self.sync.to_cmd_opts(cfg),
            order_spec: self.order.as_deref(),
            delete_spec: self.delete.as_deref(),
        }
    }
}

/// Shared arguments for `figure link` and `table link`.
#[derive(Debug, Clone, Args)]
struct XrefLinkArgs {
    /// Path to `.docx` file
    file: PathBuf,
    /// Numbering scope (`main`, `extended_data`, or `supplementary`)
    #[arg(long, default_value = "main")]
    scope: String,
    /// Numbering mode (`auto`, `flat`, or `chapter`)
    #[arg(long)]
    numbering: Option<String>,
    /// Custom caption label prefix(es) (comma-separated)
    #[arg(long)]
    label: Option<String>,
    #[command(flatten)]
    commit: CommitArgs,
    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

impl XrefLinkArgs {
    fn to_cmd_opts(&self) -> XrefLinkCmdOptions<'_> {
        XrefLinkCmdOptions {
            output: self.commit.output.as_deref(),
            scope: &self.scope,
            numbering: self.numbering.as_deref(),
            custom_label: self.label.as_deref(),
            json_out: self.json,
        }
    }
}

/// Composable paragraph scope filters shared across `read`, `search`, `lint`, `locate`, `review list`, and `math list`.
#[derive(Debug, Clone, Default, Args)]
struct ScopeFilterArgs {
    /// Select paragraphs (`p10`, `p10,p14`, `p20-p22`, `p20..p22`, `id:<paraId>`, `bm:<name>`; repeatable)
    #[arg(long = "para")]
    para: Vec<String>,
    /// Restrict to paragraphs within a section whose heading contains this text (case-insensitive)
    #[arg(long)]
    section: Option<String>,
    /// Restrict to paragraphs with this style ID or display name
    #[arg(long)]
    style: Option<String>,
    /// Restrict to paragraphs whose text contains this substring
    #[arg(long)]
    contains: Option<String>,
    /// Restrict to non-heading, non-table body paragraphs
    #[arg(long)]
    body_only: bool,
    /// Restrict to heading paragraphs
    #[arg(long)]
    headings_only: bool,
    /// Restrict to paragraphs inside tables
    #[arg(long)]
    tables_only: bool,
}

impl ScopeFilterArgs {
    fn to_scope_query(&self) -> ScopeQuery {
        ScopeQuery {
            paras: self.para.clone(),
            section: self.section.clone(),
            style: self.style.clone(),
            contains: self.contains.clone(),
            body_only: self.body_only,
            headings_only: self.headings_only,
            tables_only: self.tables_only,
        }
    }
}

/// Composable paragraph scope filters plus `--all` for `format` subcommands.
#[derive(Debug, Clone, Default, Args)]
struct FormatScopeArgs {
    /// Target all body paragraphs (combine with `--include-tables` to include table cells)
    #[arg(long)]
    all: bool,
    /// Select paragraphs (`p10`, `p10,p14`, `p20-p22`, `p20..p22`, `id:<paraId>`, `bm:<name>`; repeatable)
    #[arg(long = "para")]
    para: Vec<String>,
    /// Restrict to paragraphs within a section whose heading contains this text (case-insensitive)
    #[arg(long)]
    section: Option<String>,
    /// Restrict to paragraphs with this style ID or display name
    #[arg(long)]
    style: Option<String>,
    /// Restrict to paragraphs whose text contains this substring
    #[arg(long)]
    contains: Option<String>,
    /// Restrict to non-heading, non-table body paragraphs
    #[arg(long)]
    body_only: bool,
    /// Restrict to heading paragraphs
    #[arg(long)]
    headings_only: bool,
    /// Restrict to paragraphs inside tables
    #[arg(long)]
    tables_only: bool,
}

impl FormatScopeArgs {
    fn to_scope_query(&self) -> ScopeQuery {
        ScopeQuery {
            paras: self.para.clone(),
            section: self.section.clone(),
            style: self.style.clone(),
            contains: self.contains.clone(),
            body_only: self.body_only,
            headings_only: self.headings_only,
            tables_only: self.tables_only,
        }
    }
}

/// Shared CLI arguments for `wordx edit insert-after` and `wordx edit insert-before`.
#[derive(clap::Args)]
struct InsertParaArgs {
    /// Path to `.docx` file
    file: PathBuf,
    /// Anchor paragraph selector (`p3`, `id:<paraId>`, or `bm:<name>`)
    #[arg(long)]
    para: Option<String>,
    /// Anchor paragraph by unique substring
    #[arg(long)]
    anchor: Option<String>,
    /// Text for the new paragraph (supports inline Markdown/`$math$` unless `--plain` is set)
    #[arg(long)]
    text: String,
    /// Write modified `.docx` to a separate output path instead of overwriting the input file
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Treat `--text` as literal plain text without inline Markdown/math parsing
    #[arg(long)]
    plain: bool,
    /// Emit Word Track Changes (`<w:ins>` / `<w:del>`) instead of silent edits
    #[arg(long)]
    track: bool,
    /// Preserve cloned heading layout properties (<w:keepNext/> and <w:outlineLvl>) from the anchor paragraph
    #[arg(long)]
    preserve_heading_props: bool,
    /// Author name recorded on Track Changes elements (defaults to configured wordx author)
    #[arg(long)]
    author: Option<String>,
    /// Simulate edits and emit the report without writing any changes to disk
    #[arg(long)]
    dry_run: bool,
    /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
    #[arg(long)]
    word_sync: bool,
    /// Require the destination file's current SHA-256 hex digest to match before writing
    #[arg(long)]
    if_match: Option<String>,
    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

impl InsertParaArgs {
    fn execute(self, before: bool, cfg: &WordxConfig) -> Result<(), String> {
        cmd_edit_insert(
            &self.file,
            self.output.as_deref(),
            self.para.as_deref(),
            self.anchor.as_deref(),
            before,
            &self.text,
            self.plain,
            self.track,
            self.preserve_heading_props,
            self.author.as_deref().unwrap_or(&cfg.author),
            make_commit(self.dry_run, self.word_sync, cfg, self.if_match),
            self.json,
        )
    }
}

/// Shared arguments for `wordx sync fields`.
#[derive(Debug, Clone, Args)]
struct SyncFieldsArgs {
    /// Path to `.docx` file
    file: PathBuf,
    /// Recompute offline Zotero citation display runs before saving
    #[arg(long)]
    offline_cite_preview: bool,
    /// Citation preview style when `--offline-cite-preview` is set (`nature`, `author-year`, `gbt7714-numeric`, `gbt7714-author-year`, `ieee`, `apa7`)
    #[arg(long)]
    cite_style: Option<String>,
    /// Refresh fields via live Microsoft Word after saving
    #[arg(long)]
    word_refresh: bool,
    /// Trigger Zotero Desktop Connector refresh if available
    #[arg(long)]
    zotero_refresh: bool,
    /// Override Zotero Desktop local HTTP port (default `23119`)
    #[arg(long)]
    zotero_port: Option<u16>,
    /// Prompt Word to refresh fields automatically when the document is opened
    ///
    /// Sets `<w:updateFields w:val="true"/>` in `word/settings.xml`.
    #[arg(long)]
    update_fields_on_open: bool,
    #[command(flatten)]
    commit: CommitArgs,
    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

impl SyncFieldsArgs {
    fn execute(self, cfg: &WordxConfig) -> Result<(), String> {
        cmd_sync_fields(
            &self.file,
            self.commit.output.as_deref(),
            self.offline_cite_preview,
            self.cite_style.as_deref(),
            self.word_refresh,
            self.zotero_refresh,
            self.zotero_port,
            self.update_fields_on_open,
            make_commit_args(&self.commit, cfg),
            self.json,
        )
    }
}

/// Shared arguments for `wordx sync frontmatter`.
#[derive(Debug, Clone, Args)]
struct SyncFrontmatterArgs {
    /// Source `.docx` whose leading front-matter paragraphs are copied
    source: PathBuf,
    /// One or more sibling `.docx` target files to update
    #[arg(required = true)]
    targets: Vec<PathBuf>,
    /// Number of leading front-matter paragraphs to sync (auto-detected if omitted)
    #[arg(long)]
    paragraphs: Option<usize>,
    /// Verify front-matter parity without writing changes (exit with code 2 on mismatch)
    #[arg(long)]
    check_only: bool,
    /// Write synced target `.docx` files into this directory instead of modifying targets in place
    #[arg(long)]
    output_dir: Option<PathBuf>,
    /// Simulate edits and emit the report without writing any changes to disk
    #[arg(long)]
    dry_run: bool,
    /// Coordinate save-close-reopen with a running Microsoft Word instance for in-place writes
    #[arg(long)]
    word_sync: bool,
    /// Require the destination file's current SHA-256 hex digest to match before writing
    #[arg(long)]
    if_match: Option<String>,
    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

impl SyncFrontmatterArgs {
    fn execute(self, cfg: &WordxConfig) -> Result<(), (u8, String)> {
        cmd_sync_frontmatter(
            &self.source,
            &self.targets,
            self.paragraphs,
            self.check_only,
            self.output_dir.as_deref(),
            make_commit(self.dry_run, self.word_sync, cfg, self.if_match),
            self.json,
        )
        .map_err(|err| (err.exit_code(), err.to_string()))
    }
}

/// Shared arguments for `wordx xref sync` and `wordx sync xref`.
#[derive(Debug, Clone, Args)]
struct XrefFieldSyncArgs {
    /// Path to `.docx` file
    file: PathBuf,
    /// Prompt Word to refresh fields automatically when the document is opened
    ///
    /// Sets `<w:updateFields w:val="true"/>` in `word/settings.xml`.
    #[arg(long)]
    update_fields_on_open: bool,
    #[command(flatten)]
    commit: CommitArgs,
    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

impl XrefFieldSyncArgs {
    fn execute(self, cfg: &WordxConfig) -> Result<(), String> {
        cmd_xref_sync(
            &self.file,
            self.commit.output.as_deref(),
            self.update_fields_on_open,
            make_commit_args(&self.commit, cfg),
            self.json,
        )
    }
}

/// Shared arguments for `wordx eq sync` and `wordx sync eq`.
#[derive(Debug, Clone, Args)]
struct EqSyncArgs {
    /// Path to `.docx` file
    file: PathBuf,
    /// Equation numbering mode (`auto`, `flat`, or `chapter`)
    #[arg(long)]
    numbering: Option<String>,
    #[command(flatten)]
    track_args: TrackArgs,
    #[command(flatten)]
    commit: CommitArgs,
    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

impl EqSyncArgs {
    fn execute(self, cfg: &WordxConfig) -> Result<(), String> {
        cmd_eq_sync(
            &self.file,
            self.commit.output.as_deref(),
            self.numbering.as_deref(),
            self.track_args.track,
            self.track_args.author.as_deref().unwrap_or(&cfg.author),
            make_commit_args(&self.commit, cfg),
            self.json,
        )
    }
}

/// Shared arguments for `wordx style import` and `wordx format style-import`.
#[derive(Debug, Clone, Args)]
struct StyleImportArgs {
    /// Path to `.docx` file
    file: PathBuf,
    /// Reference `.docx` file to import style definitions from
    #[arg(long)]
    from: PathBuf,
    /// Style IDs or names to import (comma-separated or repeated; imports all if omitted)
    #[arg(long, value_delimiter = ',')]
    styles: Vec<String>,
    /// Also copy the theme from `--from`
    ///
    /// Copies `word/theme/theme1.xml` from the reference document alongside imported styles.
    #[arg(long)]
    include_theme: bool,
    /// Overwrite existing style definitions in the target document
    #[arg(long)]
    overwrite: bool,
    #[command(flatten)]
    commit: CommitArgs,
    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

impl StyleImportArgs {
    fn execute(self, cfg: &WordxConfig) -> Result<(), String> {
        cmd_style_import(
            &self.file,
            self.commit.output.as_deref(),
            &self.from,
            &self.styles,
            self.include_theme,
            self.overwrite,
            make_commit_args(&self.commit, cfg),
            self.json,
        )
    }
}

#[derive(Subcommand)]
enum SyncCmd {
    /// Refresh cached TOC, cross-reference, and offline citation fields
    ///
    /// Syncs TOC/TOF/LOT, `SEQ`/`REF`/`PAGEREF`, and offline Zotero previews (quiet-open by default), with optional live Zotero or Microsoft Word refresh.
    Fields(SyncFieldsArgs),
    /// Copy title, authors, and affiliations to sibling `.docx` files
    ///
    /// Syncs leading front-matter (title, authors with superscripts, affiliations, and corresponding author) from a source `.docx` into sibling target files.
    #[command(alias = "front-matter")]
    Frontmatter(SyncFrontmatterArgs),
    /// Auto-sync table numbers across captions and prose mentions
    ///
    /// Renumbers table captions and prose references (e.g. `Table 1`, `表1-2`) across the document and optional sibling files.
    #[command(alias = "table")]
    Tables {
        #[command(flatten)]
        args: XrefSyncArgs,
    },
    /// Auto-sync figure numbers across captions and prose mentions
    ///
    /// Renumbers figure captions and prose references (e.g. `Fig. 1`, `Fig. S1`, `图1-2`, bilingual captions, ranges, and lists).
    #[command(alias = "figure")]
    Figures {
        #[command(flatten)]
        args: XrefSyncArgs,
    },
    /// Recompute native Word cross-reference and TOC/TOF/LOT fields
    ///
    /// Updates cached display text for native Word `SEQ`, `REF`, `PAGEREF`, and `TOC`/`TOF`/`LOT` fields (quiet-open by default).
    #[command(alias = "xrefs")]
    Xref(XrefFieldSyncArgs),
    /// Auto-sync numbered equations and prose references
    ///
    /// Synchronizes equation numbers `1..N` (or chapter-numbered `#(1-2)` / `式(1-2)`) across `<m:eqArr>` equation arrays and prose mentions.
    #[command(alias = "equations", alias = "equation")]
    Eq(EqSyncArgs),
}

#[derive(Subcommand)]
enum Commands {
    /// Create a new .docx from presets, .dotx, or Markdown
    ///
    /// Create a new minimal valid `.docx` file from built-in OOXML presets, an existing `.dotx` template, a Markdown file (`--from-md`), or a `.dotx` template populated with Markdown (`--from-dotx` + `--from-md`).
    New {
        /// Output path for the newly created `.docx` file
        file: PathBuf,
        /// Built-in template preset (`blank`, `academic-en`, `academic-zh`, `nature`, `cover-letter`)
        #[arg(long, default_value = "blank")]
        preset: String,
        /// Create `.docx` from an existing Word `.dotx` template file (can be combined with `--from-md`)
        #[arg(long)]
        from_dotx: Option<PathBuf>,
        /// Convert a Markdown file (with headings, lists, tables, `$...$`/`$$...$$` math) into `.docx` (can be combined with `--from-dotx`)
        #[arg(long)]
        from_md: Option<PathBuf>,
        /// Base directory for resolving relative local Markdown image paths (defaults to `--from-md` parent directory)
        #[arg(long)]
        resource_dir: Option<PathBuf>,
        /// Strip sample body paragraphs when creating from `--from-dotx` (keep styles, headers, footers, numbering; replaces template body cleanly when combined with `--from-md`)
        #[arg(long)]
        clear_body: bool,
        /// Document title metadata
        ///
        /// Written to `docProps/core.xml` (`dc:title`).
        #[arg(long)]
        title: Option<String>,
        /// Document author metadata
        ///
        /// Written to `docProps/core.xml` (`dc:creator`).
        #[arg(long)]
        author: Option<String>,
        /// Page paper size (`a4` or `letter`)
        #[arg(long, default_value = "a4")]
        paper: String,
        /// Overwrite destination file if it already exists
        #[arg(long)]
        force: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Inspect document structure, citations, math, and stats
    ///
    /// Inspect package structure, XML namespaces, citations, math equations, and revision statistics.
    Inspect {
        /// Path to `.docx` file
        file: PathBuf,
        /// Skip expensive deep scans for faster summary output
        #[arg(long)]
        fast: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Show heading hierarchy, sections, and table/figure counts
    Outline {
        /// Path to `.docx` file
        file: PathBuf,
        /// Target document part (`body` or `word/...`)
        #[arg(long)]
        part: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Compute EN/CJK word counts, reading time, and breakdowns
    ///
    /// Compute English/CJK word counts, reading time, structural totals, and per-section breakdowns.
    Stats {
        /// Path to `.docx` file
        file: PathBuf,
        /// Revision view for word/character counts (`final` or `original`)
        #[arg(long, default_value = "final")]
        view: String,
        /// Include per-section word count breakdown
        #[arg(long)]
        by_section: bool,
        /// Exclude text inside tables from counts
        ///
        /// Excludes text inside `<w:tbl>` table elements when computing word and character counts.
        #[arg(long)]
        exclude_tables: bool,
        /// Include footnote and endnote text in counts
        #[arg(long)]
        include_footnotes: bool,
        /// Restrict statistics to the section whose heading matches this substring
        #[arg(long)]
        section: Option<String>,
        /// Count only body paragraphs (exclude headings, captions, and references)
        #[arg(long)]
        body_only: bool,
        /// Exclude bibliography/reference sections from counts
        #[arg(long)]
        exclude_refs: bool,
        /// Exclude figure and table caption paragraphs from counts
        #[arg(long)]
        exclude_captions: bool,
        /// Comma-separated section heading substrings to exclude from counts
        #[arg(long, value_delimiter = ',')]
        exclude_sections: Vec<String>,
        /// Write computed word and character counts back to document properties
        ///
        /// Updates cached word and character statistics in `docProps/app.xml`.
        #[arg(long)]
        sync_app_xml: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Read paragraphs with folded math and citation markers
    Read {
        /// Path to .docx file
        file: PathBuf,
        #[command(flatten)]
        scope: ScopeFilterArgs,
        /// Inclusive paragraph index range (`p0..p10` or `p0-p10`)
        #[arg(long)]
        range: Option<String>,
        /// Target OOXML part (`body`, `all`, `header1`, `footer1`, `footnotes`, `endnotes`, `comments`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        /// Output format (`md` or `json`)
        #[arg(long, value_enum, default_value_t = ReadFormat::Md)]
        format: ReadFormat,
        /// Revision view (`final`, `original`, or `markup`)
        #[arg(long, value_enum, default_value_t = ReadView::Final)]
        view: ReadView,
        /// Render table rows inline as Markdown pipe rows instead of per-cell paragraphs
        #[arg(long)]
        inline_tables: bool,
        /// Include footnote/endnote annotations inline
        #[arg(long)]
        include_notes: bool,
        /// Include comment annotations inline
        #[arg(long)]
        include_comments: bool,
        /// Maximum number of items to return
        #[arg(long)]
        limit: Option<usize>,
        /// Number of leading items to skip
        #[arg(long)]
        offset: Option<usize>,
        /// Soft character budget for paginated output
        #[arg(long)]
        max_chars: Option<usize>,
    },
    /// Search document text by substring or regex
    Search {
        /// Path to .docx file
        file: PathBuf,
        /// Literal substring or regex pattern (with `--regex`)
        pattern: String,
        /// Target part (`body`, `all`, `header1`, `footer1`, `footnotes`, `endnotes`, `comments`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        #[command(flatten)]
        scope: ScopeFilterArgs,
        /// Interpret `pattern` as a Rust regular expression
        #[arg(long)]
        regex: bool,
        /// Revision view (`final`, `original`, or `markup`)
        #[arg(long, value_enum, default_value_t = ReadView::Final)]
        view: ReadView,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
        /// Maximum number of hits to return
        #[arg(long)]
        limit: Option<usize>,
        /// Number of leading hits to skip
        #[arg(long)]
        offset: Option<usize>,
        /// Soft character budget for paginated output
        #[arg(long)]
        max_chars: Option<usize>,
    },
    /// Validate document XML, namespaces, media, and citations
    ///
    /// Validate XML well-formedness, `mc:Ignorable` namespaces, package media integrity, and citation JSON/XML structure.
    Validate {
        /// Path to `.docx` file
        file: PathBuf,
        /// Treat validation warnings as errors (exit non-zero)
        #[arg(long)]
        strict: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Check academic typography, spacing, dashes, and hygiene
    ///
    /// Run academic and OOXML hygiene checks (spacing, dashes, p-values, math slashes, fonts, and layout).
    Lint {
        /// Path to .docx file
        file: PathBuf,
        /// Rule profile (`general`, `academic`, `nature`, or `submission`)
        #[arg(long, value_enum)]
        profile: Option<ProfileArg>,
        /// Exit non-zero on findings at or above this severity
        #[arg(long, value_enum, default_value_t = FailOn::None)]
        fail_on: FailOn,
        /// Optional paragraph index range (`p0..p10` or `p0-p10`)
        #[arg(long)]
        range: Option<String>,
        #[command(flatten)]
        scope: ScopeFilterArgs,
        /// Include document-level findings (`para_idx: null`) when scope filters are active
        #[arg(long)]
        include_doc_issues: bool,
        /// Emit unified JSON report `{ profile, summary, findings }`
        #[arg(long)]
        json: bool,
    },
    /// Validate and lint a directory or glob of .docx files
    ///
    /// Validate and lint a directory or glob of `.docx` files sequentially with bounded O(single-doc) memory.
    CheckDir {
        /// Directory path or glob pattern (e.g. papers or papers/**/*.docx)
        target: String,
        /// Lint rule profile (`general`, `academic`, `nature`, or `submission`)
        #[arg(long, value_enum)]
        profile: Option<ProfileArg>,
        /// Exit non-zero on findings at or above this severity (`none`, `error`, or `warning`)
        #[arg(long, value_enum, default_value_t = FailOn::Error)]
        fail_on: FailOn,
        /// Recurse into subdirectories when `target` is a directory
        #[arg(short, long)]
        recursive: bool,
        /// Enable strict validation mode for each `.docx` file
        #[arg(long)]
        strict: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Edit paragraphs (replace, insert, delete, split, append)
    Edit {
        #[command(subcommand)]
        action: EditCmd,
    },
    /// Format text, paragraphs, pages, styles, fonts, and TOC
    Format {
        #[command(subcommand)]
        action: FormatCmd,
    },
    /// Read, edit, style, resize, merge, split, and export tables
    Table {
        #[command(subcommand)]
        action: TableCmd,
    },
    /// Run a transactional JSON batch of edits and review ops
    #[command(after_help = concat!(
        "Example script.json (atomic single-write execution; prefer over shell `for` loops to save SSD writes):\n",
        "  {\"ops\":[",
        "{\"op\":\"replace_text\",\"para\":\"p0\",\"old\":\"draft\",\"new\":\"final\"},",
        "{\"op\":\"format_para\",\"range\":\"p1-p5\",\"space_before\":\"0pt\",\"space_after\":\"6pt\"}",
        "]}"
    ))]
    Batch {
        /// Path to `.docx` file
        file: PathBuf,
        /// Path to JSON batch script file (`{"ops": [...]}`)
        #[arg(long)]
        script: PathBuf,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Default Track Changes mode (`<w:ins>`/`<w:del>`) for batch ops that support it
        #[arg(long)]
        track: bool,
        /// Default Track Changes author name for batch ops
        #[arg(long)]
        author: Option<String>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Inspect, accept, or reject Track Changes revisions
    Review {
        #[command(subcommand)]
        action: ReviewCmd,
    },
    /// List, add, resolve, strip, or export reviewer comments
    Comments {
        #[command(subcommand)]
        action: CommentsCmd,
    },
    /// Manage Zotero, EndNote, Mendeley, and NoteExpress citations
    Cite {
        #[command(subcommand)]
        action: CiteCmd,
    },
    /// Render LaTeX math and manage native Word equations
    ///
    /// Compile LaTeX-subset math into Word-native `<m:oMath>` XML and list, replace, or delete document equations.
    Math {
        #[command(subcommand)]
        action: MathCmd,
    },
    /// Query live Microsoft Word for rendered page and line
    Locate {
        /// Path to .docx file
        file: PathBuf,
        /// Literal phrase to locate in Microsoft Word (alias `--text`)
        #[arg(long, alias = "text")]
        query: Option<String>,
        /// Paragraph range (`p0..p10` or `p0-p10`)
        #[arg(long)]
        range: Option<String>,
        #[command(flatten)]
        scope: ScopeFilterArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Inspect, insert, replace, resize, audit, and sync figures
    ///
    /// DrawingML figure inspection, replacement, insertion, property updates, auditing, and auto cross-reference management.
    Figure {
        #[command(subcommand)]
        action: FigureCmd,
    },
    /// List or synchronize native Word cross-reference fields
    ///
    /// List or synchronize native Word `SEQ`, `REF`, and `PAGEREF` cross-reference fields.
    Xref {
        #[command(subcommand)]
        action: XrefCmd,
    },
    /// Sync and link numbered equations and prose references
    ///
    /// Auto-sync and link equation cross-references (`<m:eqArr>` `#(n)` and `Eq. (N)`).
    Eq {
        #[command(subcommand)]
        action: EqCmd,
    },
    /// Generate a word-level Track Changes redline diff
    Diff {
        /// Path to the original/baseline `.docx` manuscript
        old: PathBuf,
        /// Path to the revised `.docx` manuscript
        new: PathBuf,
        /// Output path for the redlined `.docx` containing Track Changes
        #[arg(short, long)]
        output: PathBuf,
        /// Author name recorded on generated `<w:ins>`/`<w:del>` Track Changes
        #[arg(long)]
        author: Option<String>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Combine multiple .docx documents onto a base document
    ///
    /// Concatenate multiple `.docx` documents onto a base `.docx` with ID, style, and media remapping.
    Merge {
        /// Path to the primary base `.docx` file
        base: PathBuf,
        /// One or more `.docx` files to append onto `base` in order
        #[arg(required = true, num_args = 1..)]
        parts: Vec<PathBuf>,
        /// Output path for the merged `.docx` file
        #[arg(short, long)]
        output: PathBuf,
        /// Break inserted between merged documents (`page`, `section`, or `none`)
        #[arg(long = "break", default_value = "page")]
        break_kind: String,
        /// Keep source document style definitions by renaming conflicting style IDs
        #[arg(long)]
        preserve_styles: bool,
        /// Overwrite output file if it already exists
        #[arg(long)]
        force: bool,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Split a .docx by heading, section, or paragraph range
    Split {
        /// Path to `.docx` file
        file: PathBuf,
        /// Destination directory where split `.docx` files are written
        #[arg(long)]
        out_dir: PathBuf,
        /// Split boundary mode (`heading1`, `heading2`, or `section`)
        #[arg(long)]
        by: Option<String>,
        /// Comma-separated paragraph ranges to extract (e.g. `p0..p15,p16..p40`)
        #[arg(long)]
        ranges: Option<String>,
        /// Filename prefix for generated split `.docx` files
        #[arg(long)]
        prefix: Option<String>,
        /// Overwrite existing split `.docx` files in `--out-dir`
        #[arg(long)]
        force: bool,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Restore a .docx from its rolling session backup
    ///
    /// Restore a `.docx` file from its single rolling `*.backup_session.docx` backup (alias: `restore-backup`).
    #[command(visible_alias = "restore-backup")]
    Undo {
        /// Path to `.docx` file
        file: PathBuf,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// List, add, delete, convert, or configure notes
    ///
    /// List, add, delete, convert, or configure footnotes and endnotes.
    Footnote {
        #[command(subcommand)]
        action: FootnoteCmd,
    },
    /// Strip metadata, hidden text, macros, or author details
    ///
    /// Inspect or strip identifying metadata (`docProps/core.xml`, `docProps/app.xml`), anonymize authors, strip `w:rsid*` attributes, prune unused `word/media/` files, or fix `<wp:docPr>` IDs.
    Sanitize {
        /// Path to .docx file
        file: PathBuf,
        /// Inspect security and metadata risks without modifying the document
        #[arg(long)]
        inspect_only: bool,
        /// Replace reviewer/comment author names with this generic label
        #[arg(long)]
        anonymize_authors: Option<String>,
        /// Strip `w:rsid*` revision-session attributes across XML parts
        #[arg(long)]
        strip_rsids: bool,
        /// Remove unreferenced files from `word/media/`
        #[arg(long)]
        prune_unused_media: bool,
        /// Reassign duplicate `<wp:docPr>` and `<pic:cNvPr>` IDs to unique positive integers
        #[arg(long)]
        fix_docpr_ids: bool,
        /// Strip VBA macro (`vbaProject.bin`) and ActiveX parts/relationships
        #[arg(long)]
        strip_macros: bool,
        /// Strip external attached template relationships (`attachedTemplate`)
        #[arg(long)]
        strip_external_templates: bool,
        /// Strip external tracking relationships (e.g. external image/media links)
        #[arg(long)]
        strip_tracking_links: bool,
        /// Remove hidden text runs (`<w:vanish/>`)
        #[arg(long)]
        strip_hidden: bool,
        /// Remove `<w:updateFields/>` from `word/settings.xml`
        #[arg(long)]
        clear_update_fields: bool,
        /// Force scrubbing identifying metadata (`core.xml` / `app.xml`) even when running structural cleanup flags
        #[arg(long, conflicts_with = "keep_metadata")]
        strip_metadata: bool,
        /// Preserve identifying metadata (`core.xml` / `app.xml`) when sanitizing other properties
        #[arg(long, conflicts_with = "strip_metadata")]
        keep_metadata: bool,
        #[command(flatten)]
        commit: CommitArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// List, add, update, or validate external hyperlinks
    Link {
        #[command(subcommand)]
        action: LinkCmd,
    },
    /// Export a .docx to PDF, PNG page images, or Markdown
    Export {
        #[command(subcommand)]
        action: ExportCmd,
    },
    /// Inspect, insert, or restart bulleted and numbered lists
    ///
    /// Inspect, insert, or restart native Word `word/numbering.xml` bulleted, decimal, and outline lists.
    List {
        #[command(subcommand)]
        action: ListCmd,
    },
    /// Inspect, edit, or unlink per-section page headers
    Header {
        #[command(subcommand)]
        action: HeaderFooterCmd,
    },
    /// Inspect, edit, or unlink per-section page footers
    Footer {
        #[command(subcommand)]
        action: HeaderFooterCmd,
    },
    /// Inspect and update Word Content Controls
    ///
    /// Inspect and update Word Content Controls (`<w:sdt>`) while preserving `<w:sdtPr>` metadata, tags, aliases, and data bindings.
    Sdt {
        #[command(subcommand)]
        action: SdtCmd,
    },
    /// List, read, and update textboxes across document views
    ///
    /// List, read, and update textboxes (`<wps:txbx>` / `<v:textbox>`) while keeping `<mc:Choice>` and `<mc:Fallback>` views synchronized.
    Textbox {
        #[command(subcommand)]
        action: TextboxCmd,
    },
    /// List, add, or delete Word bookmarks
    ///
    /// List, add, or delete Word bookmarks (`<w:bookmarkStart>` / `<w:bookmarkEnd>`).
    Bookmark {
        #[command(subcommand)]
        action: BookmarkCmd,
    },
    /// Inspect or fill {{key}} template placeholders
    Template {
        #[command(subcommand)]
        action: TemplateCmd,
    },
    /// Read or update document properties and custom metadata
    ///
    /// Read or update `docProps/core.xml`, `docProps/app.xml`, and non-Zotero `docProps/custom.xml` document metadata.
    Meta {
        #[command(subcommand)]
        action: MetaCmd,
    },
    /// Inspect, set, or clear document editing protection
    ///
    /// Inspect, set, or clear Word document editing protection (`<w:documentProtection>` in `word/settings.xml`).
    Protect {
        #[command(subcommand)]
        action: ProtectCmd,
    },
    /// Import style definitions and theme from a reference .docx
    Style {
        #[command(subcommand)]
        action: StyleCmd,
    },
    /// List, inspect, and update embedded charts and sheet data
    ///
    /// List, inspect, and update native DrawingML charts (`chart*.xml`) and embedded `.xlsx` spreadsheets.
    Chart {
        #[command(subcommand)]
        action: ChartCmd,
    },
    /// Synchronize fields, front-matter, tables, figures, and eqs
    ///
    /// Unified entry point for synchronizing cached fields, front-matter, tables, figures, cross-references, and equations.
    Sync {
        #[command(subcommand)]
        action: SyncCmd,
    },
    /// Refresh cached TOC, cross-ref, and offline citation fields
    ///
    /// Sync TOC/TOF/LOT, `SEQ`/`REF`/`PAGEREF`, and offline Zotero previews (quiet-open by default), and optionally probe live Zotero or Microsoft Word.
    SyncFields {
        /// Path to `.docx` file
        file: PathBuf,
        /// Recompute offline Zotero citation display runs before saving
        #[arg(long)]
        offline_cite_preview: bool,
        /// Citation preview style when `--offline-cite-preview` is set (`nature`, `author-year`, `gbt7714-numeric`, `gbt7714-author-year`, `ieee`, `apa7`)
        #[arg(long)]
        cite_style: Option<String>,
        /// Refresh fields via live Microsoft Word after saving
        #[arg(long)]
        word_refresh: bool,
        /// Trigger Zotero Desktop Connector refresh if available
        #[arg(long)]
        zotero_refresh: bool,
        /// Override Zotero Desktop local HTTP port (default `23119`)
        #[arg(long)]
        zotero_port: Option<u16>,
        /// Prompt Word to refresh fields automatically when the document is opened
        ///
        /// Sets `<w:updateFields w:val="true"/>` in `word/settings.xml`.
        #[arg(long)]
        update_fields_on_open: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Copy title, authors, and affiliations to sibling files
    ///
    /// Sync leading front-matter (title, authors+superscripts, affiliations, corresponding author) from a source `.docx` into sibling target `.docx` files.
    SyncFrontmatter {
        /// Source `.docx` whose leading front-matter paragraphs are copied
        source: PathBuf,
        /// One or more sibling `.docx` target files to update
        #[arg(required = true)]
        targets: Vec<PathBuf>,
        /// Number of leading front-matter paragraphs to sync (auto-detected if omitted)
        #[arg(long)]
        paragraphs: Option<usize>,
        /// Verify front-matter parity without writing changes (exit with code 2 on mismatch)
        #[arg(long)]
        check_only: bool,
        /// Write synced target `.docx` files into this directory instead of modifying targets in place
        #[arg(long)]
        output_dir: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Coordinate save-close-reopen with a running Microsoft Word instance for in-place writes
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Diagnose local Zotero, Word/LibreOffice, and temp setup
    ///
    /// Diagnose local wordx environment (`config.toml`, Zotero SQLite, Better BibTeX RPC, Word/LibreOffice, temp/RAM disk).
    Doctor {
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Generate shell completions (bash, zsh, fish, PowerShell)
    Completions {
        /// Target shell (`bash`, `zsh`, `fish`, or `powershell`)
        #[arg(value_enum)]
        shell: CompletionShell,
    },
    /// Start sandboxed Model Context Protocol (MCP) stdio server
    Mcp {
        /// Sandbox directory root(s) allowed for MCP file reads and writes (repeatable; defaults to current dir if no root flags are given)
        #[arg(long = "allow-dir")]
        allow_dirs: Vec<PathBuf>,
        /// Read-only sandbox directory root(s) allowed for MCP file reads (repeatable)
        #[arg(long = "allow-read-dir")]
        allow_read_dirs: Vec<PathBuf>,
        /// Writable sandbox directory root(s) allowed for MCP file writes (repeatable)
        #[arg(long = "allow-write-dir")]
        allow_write_dirs: Vec<PathBuf>,
        /// Disable all mutating MCP tools (allow read/inspect/validate/lint only)
        #[arg(long)]
        read_only: bool,
        /// Default Track Changes / comment author name for this MCP session
        #[arg(long)]
        author: Option<String>,
        /// Comma-separated MCP toolsets to expose (`core`, `cite`, `xref`, `review`, `layout`, `all`)
        #[arg(long = "toolset", value_delimiter = ',')]
        toolsets: Vec<String>,
        /// Wrap document-derived text in untrusted-content delimiter fences in MCP responses
        #[arg(long)]
        untrusted_fence: bool,
        /// Disallow overwriting input files in place (require explicit `output` path)
        #[arg(long)]
        no_overwrite: bool,
    },
    /// Register the wordx MCP server and install the agent skill
    ///
    /// Register the wordx MCP server in a supported client config and install the bundled agent SKILL.md.
    Setup {
        /// Target MCP client (`claude-code`, `cursor`, `antigravity`, or `claude-desktop`)
        #[arg(long, value_enum)]
        client: setup_cmds::SetupClient,
        /// Override target MCP client JSON config path
        #[arg(long)]
        config_path: Option<PathBuf>,
        /// Override directory where `SKILL.md` is installed
        #[arg(long)]
        skill_dir: Option<PathBuf>,
        /// Skip installing the bundled `SKILL.md` agent skill
        #[arg(long)]
        skip_skill: bool,
        /// Overwrite a different existing `mcpServers.wordx` entry or user-edited `SKILL.md`
        #[arg(long)]
        force: bool,
        /// Preview target paths and config changes without writing to disk
        #[arg(long)]
        dry_run: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
        /// Sandbox directory root(s) allowed for MCP file reads and writes (repeatable)
        #[arg(long = "allow-dir")]
        allow_dirs: Vec<PathBuf>,
        /// Read-only sandbox directory root(s) allowed for MCP file reads (repeatable)
        #[arg(long = "allow-read-dir")]
        allow_read_dirs: Vec<PathBuf>,
        /// Writable sandbox directory root(s) allowed for MCP file writes (repeatable)
        #[arg(long = "allow-write-dir")]
        allow_write_dirs: Vec<PathBuf>,
        /// Disable all mutating MCP tools (allow read/inspect/validate/lint only)
        #[arg(long)]
        read_only: bool,
        /// Default Track Changes / comment author name for this MCP session
        #[arg(long)]
        author: Option<String>,
        /// Comma-separated MCP toolsets to expose (`core`, `cite`, `xref`, `review`, `layout`, `all`)
        #[arg(long = "toolset", value_delimiter = ',')]
        toolsets: Vec<String>,
        /// Wrap document-derived text in untrusted-content delimiter fences in MCP responses
        #[arg(long)]
        untrusted_fence: bool,
        /// Disallow overwriting input files in place (require explicit `output` path)
        #[arg(long)]
        no_overwrite: bool,
    },
}

#[derive(Subcommand)]
enum EditCmd {
    /// Surgically replace text inside a paragraph, including across `<m:oMath>` and citation field barriers via visible-text anchors or `{{MATH}}`/`{{FIELD}}`/`{{BARRIER}}` placeholders (keeps math & fields untouched)
    ReplaceText {
        /// Path to `.docx` file
        file: PathBuf,
        /// Target OOXML part (`body`, `footnotes`, `endnotes`, `header1`, `footer1`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        /// Target paragraph selector (`p3`, `id:<paraId>`, or `bm:<name>`)
        #[arg(long)]
        para: Option<String>,
        /// Target paragraph by unique substring anchor
        #[arg(long)]
        anchor: Option<String>,
        /// Existing text substring to replace (supports `{{MATH}}`/`{{FIELD}}`/`{{BARRIER}}` placeholders)
        #[arg(long)]
        old: String,
        /// Replacement text (supports `**bold**`, `*italic*`, `^sup^`, `~sub~`, `$math$`, or plain with `--plain`)
        #[arg(long)]
        new: String,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Replace all matching occurrences across the document/part instead of requiring a single match
        #[arg(long)]
        all: bool,
        /// Treat `--new` as literal plain text without inline Markdown/math parsing
        #[arg(long)]
        plain: bool,
        /// Emit Word Track Changes (`<w:ins>` / `<w:del>`) instead of silent edits
        #[arg(long)]
        track: bool,
        /// Emit word-level `<w:ins>`/`<w:del>` Track Changes diffs instead of whole-match replacement (default `true`)
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        word_diff: bool,
        /// Include paragraphs inside `<w:sdt>` Content Controls when matching
        #[arg(long)]
        include_sdt: bool,
        /// Preserve matching inline `<w:vertAlign>` superscript/subscript spans when replacing text (especially with `--plain`)
        #[arg(long)]
        preserve_vert_align: bool,
        /// Author name recorded on Track Changes elements (defaults to configured wordx author)
        #[arg(long)]
        author: Option<String>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Insert a new styled paragraph after the anchor paragraph
    InsertAfter {
        #[command(flatten)]
        args: InsertParaArgs,
    },
    /// Insert a new styled paragraph before the anchor paragraph
    InsertBefore {
        #[command(flatten)]
        args: InsertParaArgs,
    },
    /// Delete a paragraph (or mark as <w:del> when --track is set)
    DeletePara {
        /// Path to `.docx` file
        file: PathBuf,
        /// Target paragraph selector (`p3`, `id:<paraId>`, or `bm:<name>`)
        #[arg(long)]
        para: Option<String>,
        /// Target paragraph by unique substring
        #[arg(long)]
        anchor: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Emit Word Track Changes (`<w:ins>` / `<w:del>`) instead of silent edits
        #[arg(long)]
        track: bool,
        /// Author name recorded on Track Changes elements (defaults to configured wordx author)
        #[arg(long)]
        author: Option<String>,
        /// Allow deleting a paragraph that contains live Zotero/EndNote citation fields
        #[arg(long)]
        allow_citation_delete: bool,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Parse Markdown (headings, lists, tables, $...$/$$...$$ math) and append OOXML blocks via PatchSet
    AppendMd {
        /// Path to `.docx` file
        file: PathBuf,
        /// Inline Markdown string to convert and append
        #[arg(long)]
        md: Option<String>,
        /// Path to Markdown file to convert and append
        #[arg(long)]
        md_file: Option<PathBuf>,
        /// Base directory for resolving relative local Markdown image paths (defaults to `--md-file` parent directory or current directory)
        #[arg(long)]
        resource_dir: Option<PathBuf>,
        /// Insert converted blocks after this paragraph selector or anchor (appends to body end if omitted)
        #[arg(long)]
        after: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Emit Word Track Changes (`<w:ins>` / `<w:del>`) instead of silent edits
        #[arg(long)]
        track: bool,
        /// Author name recorded on Track Changes elements (defaults to configured wordx author)
        #[arg(long)]
        author: Option<String>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Split a paragraph at an anchor or character offset while preserving run styles, bookmarks, and Track Changes
    SplitPara {
        /// Path to .docx file
        file: PathBuf,
        /// Target OOXML part (`body`, `footnotes`, `endnotes`, `header1`, `footer1`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        /// Target paragraph selector (`p3`, `id:HEX`, or `bm:NAME`)
        #[arg(long)]
        para: Option<String>,
        /// Target paragraph by unique substring anchor
        #[arg(long)]
        anchor: Option<String>,
        /// Split immediately after this substring inside the target paragraph
        #[arg(long, conflicts_with_all = ["before", "at_char"])]
        after: Option<String>,
        /// Split immediately before this substring inside the target paragraph
        #[arg(long, conflicts_with_all = ["after", "at_char"])]
        before: Option<String>,
        /// Split at this 0-based Unicode character offset in the paragraph's text
        #[arg(long, conflicts_with_all = ["after", "before"])]
        at_char: Option<usize>,
        /// 1-based occurrence index when `--after` or `--before` appears multiple times
        #[arg(long)]
        occurrence: Option<usize>,
        /// Preserve cloned heading layout properties (`<w:keepNext/>` / `<w:outlineLvl>`) on the second paragraph
        #[arg(long)]
        preserve_heading_props: bool,
        #[command(flatten)]
        track_args: TrackArgs,
        #[command(flatten)]
        commit: CommitArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum TableCmd {
    /// List tables with dimensions
    List {
        /// Path to `.docx` file
        file: PathBuf,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Read a table's cells in Markdown or JSON
    Read {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based table index in document order
        #[arg(long, default_value_t = 0)]
        table: usize,
        /// Output format (`md` or `json`)
        #[arg(long, value_enum, default_value_t = ReadFormat::Md)]
        format: ReadFormat,
    },
    /// Update a cell's content while preserving borders, widths, and styles
    SetCell {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based table index
        #[arg(long, default_value_t = 0)]
        table: usize,
        /// 0-based row index
        #[arg(long)]
        row: usize,
        /// 0-based column index
        #[arg(long)]
        col: usize,
        /// New cell text (or inline Markdown/`$math$` when `--markup` is set)
        #[arg(long)]
        text: String,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Parse inline Markdown (`**bold**`, `*italic*`, `^sup^`, `~sub~`, `$math$`) in `--text`
        #[arg(long)]
        markup: bool,
        /// Emit Word Track Changes (`<w:ins>` / `<w:del>`) instead of silent edits
        #[arg(long)]
        track: bool,
        /// Author name recorded on Track Changes elements (defaults to configured wordx author)
        #[arg(long)]
        author: Option<String>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
    },
    /// Append a new row cloning the last row's exact styling
    AppendRow {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based table index
        #[arg(long, default_value_t = 0)]
        table: usize,
        /// Delimited cell values for the new row (split by `--delimiter`)
        #[arg(long)]
        cells: String,
        /// Column delimiter splitting `--cells` (default `|`)
        #[arg(long, default_value = "|")]
        delimiter: String,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Parse inline Markdown/`$math$` in each cell value
        #[arg(long)]
        markup: bool,
        /// Emit Word Track Changes (`<w:ins>` / `<w:del>`) instead of silent edits
        #[arg(long)]
        track: bool,
        /// Author name recorded on Track Changes elements (defaults to configured wordx author)
        #[arg(long)]
        author: Option<String>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
    },
    /// Toggle a Unicode checkbox (□/☑) by label
    Checkbox {
        /// Path to `.docx` file
        file: PathBuf,
        /// Label substring identifying the target checkbox cell/paragraph
        #[arg(long)]
        label: String,
        /// Checkbox state (`true` for ☑, `false` for ☐)
        #[arg(long, action = clap::ArgAction::Set)]
        checked: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Emit Word Track Changes (`<w:ins>` / `<w:del>`) instead of silent edits
        #[arg(long)]
        track: bool,
        /// Author name recorded on Track Changes elements (defaults to configured wordx author)
        #[arg(long)]
        author: Option<String>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
    },
    /// Auto-sync table numbers 1..N (or chapter-numbered e.g. 表1-2) across captions and prose mentions
    Sync {
        #[command(flatten)]
        args: XrefSyncArgs,
    },
    /// Physically delete/reorder table+caption blocks (e.g. --delete 1-2 or --delete 4) and auto-sync all cross-references
    Reorder {
        #[command(flatten)]
        args: XrefReorderArgs,
    },
    /// Upgrade plain-text table captions & prose mentions into native bookmarks + SEQ/REF fields
    Link {
        #[command(flatten)]
        args: XrefLinkArgs,
    },
    /// Apply a table formatting preset (three-line, apa, ieee, grid)
    Style {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based table index
        #[arg(long, default_value_t = 0)]
        table: usize,
        /// Table border/layout preset (`three-line`, `apa`, `ieee`, or `grid`)
        #[arg(long, default_value = "three-line")]
        preset: String,
        /// Do not set `<w:tblHeader/>` on the first row
        #[arg(long)]
        no_repeat_header: bool,
        /// Allow table rows to split across page breaks (omit `<w:cantSplit/>`)
        #[arg(long)]
        allow_row_split: bool,
        #[command(flatten)]
        track_args: TrackArgs,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Insert a new row before --before-row cloning exact border and cell styles
    InsertRow {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based table index
        #[arg(long, default_value_t = 0)]
        table: usize,
        /// 0-based row index before which the new row is inserted (alias `--row`)
        #[arg(long, alias = "row")]
        before_row: usize,
        /// Delimited cell values for the inserted row (split by `--delimiter`)
        #[arg(long)]
        cells: String,
        /// Column delimiter splitting `--cells` (default `|`)
        #[arg(long, default_value = "|")]
        delimiter: String,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Parse inline Markdown/`$math$` in each cell value
        #[arg(long)]
        markup: bool,
        /// Emit Word Track Changes (`<w:ins>` / `<w:del>`) instead of silent edits
        #[arg(long)]
        track: bool,
        /// Author name recorded on Track Changes elements (defaults to configured wordx author)
        #[arg(long)]
        author: Option<String>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Delete a table row by index
    DeleteRow {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based table index
        #[arg(long, default_value_t = 0)]
        table: usize,
        /// 0-based row index to delete
        #[arg(long)]
        row: usize,
        /// Allow deleting a row that contains live Zotero/EndNote citation fields
        #[arg(long)]
        allow_citation_delete: bool,
        /// Emit Word Track Changes (`<w:ins>` / `<w:del>`) instead of silent edits
        #[arg(long)]
        track: bool,
        /// Author name recorded on Track Changes elements (defaults to configured wordx author)
        #[arg(long)]
        author: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Merge a rectangular range of cells (r1,c1)..(r2,c2) using gridSpan and vMerge
    Merge {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based table index
        #[arg(long, default_value_t = 0)]
        table: usize,
        /// Top-left 0-based row index
        #[arg(long)]
        r1: usize,
        /// Top-left 0-based column index
        #[arg(long)]
        c1: usize,
        /// Bottom-right 0-based row index (inclusive)
        #[arg(long)]
        r2: usize,
        /// Bottom-right 0-based column index (inclusive)
        #[arg(long)]
        c2: usize,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Split a horizontally/vertically merged cell back into individual cells
    Split {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based table index
        #[arg(long, default_value_t = 0)]
        table: usize,
        /// 0-based row index of the merged cell
        #[arg(long)]
        row: usize,
        /// 0-based column index of the merged cell
        #[arg(long)]
        col: usize,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Set custom table column widths (units or percentages)
    ///
    /// Set custom column widths (in twips, 1/20 pt, or percentages) while syncing `w:tblGrid` and `w:tcW`.
    Widths {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based table index
        #[arg(long, default_value_t = 0)]
        table: usize,
        /// Comma-separated column widths (1/20 pt units, or percentages with `--percent`)
        ///
        /// Comma-separated column widths in twips (1/20 pt), or percentages of total table width when `--percent` is set. Updates both `w:tblGrid` and `w:tcW`.
        #[arg(long)]
        widths: String,
        /// Interpret `--widths` as percentages of total table width
        ///
        /// Interpret `--widths` as percentages of total table width instead of twips (1/20 pt).
        #[arg(long)]
        percent: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Set table row, cell, alignment, shading, and padding properties
    ///
    /// Set row, cell, and table properties including repeating headers (`tblHeader`), row page-break lock (`cantSplit`), shading, vertical/horizontal alignment, border presets, and cell padding (`tblCellMar`).
    Props {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based table index
        #[arg(long, default_value_t = 0)]
        table: usize,
        /// Target 0-based row indices or ranges (e.g. `0`, `0,2`, `1-3`)
        #[arg(long)]
        rows: Option<String>,
        /// Target 0-based column indices or ranges (e.g. `0`, `0,2`, `1-3`)
        #[arg(long)]
        cols: Option<String>,
        /// Repeat targeted row(s) as header across page breaks (`true` or `false`)
        ///
        /// Sets or clears `<w:tblHeader/>` on targeted rows.
        #[arg(long, action = clap::ArgAction::Set)]
        tbl_header: Option<bool>,
        /// Prevent targeted row(s) from splitting across pages (`true` or `false`)
        ///
        /// Sets or clears `<w:cantSplit/>` on targeted rows.
        #[arg(long, action = clap::ArgAction::Set)]
        cant_split: Option<bool>,
        /// Cell background fill hex color (`RRGGBB` e.g. `F2F2F2`, or `clear`/`auto`)
        #[arg(long)]
        shading: Option<String>,
        /// Cell vertical alignment (`top`, `center`, or `bottom`)
        #[arg(long)]
        v_align: Option<String>,
        /// Horizontal alignment (`left`, `center`, or `right`; table-level when `--rows`/`--cols` omitted, cell-level otherwise)
        #[arg(long)]
        h_align: Option<String>,
        /// Border preset (`three-line`, `apa`, `ieee`, or `grid`)
        #[arg(long)]
        preset: Option<String>,
        /// Uniform cell padding for all four sides (1/20 pt units)
        ///
        /// Uniform cell padding in twips (1/20 pt) for all four sides (`<w:tblCellMar>`).
        #[arg(long)]
        margin: Option<u32>,
        /// Top cell padding (1/20 pt units; overrides `--margin`)
        ///
        /// Top cell padding in twips (1/20 pt); overrides `--margin`.
        #[arg(long)]
        margin_top: Option<u32>,
        /// Bottom cell padding (1/20 pt units; overrides `--margin`)
        ///
        /// Bottom cell padding in twips (1/20 pt); overrides `--margin`.
        #[arg(long)]
        margin_bottom: Option<u32>,
        /// Left cell padding (1/20 pt units; overrides `--margin`)
        ///
        /// Left cell padding in twips (1/20 pt); overrides `--margin`.
        #[arg(long)]
        margin_left: Option<u32>,
        /// Right cell padding (1/20 pt units; overrides `--margin`)
        ///
        /// Right cell padding in twips (1/20 pt); overrides `--margin`.
        #[arg(long)]
        margin_right: Option<u32>,
        /// Enable or disable Fit Text on targeted cells
        ///
        /// Sets or clears `<w:tcFitText/>` on targeted cells.
        #[arg(long, action = clap::ArgAction::Set)]
        fit_text: Option<bool>,
        #[command(flatten)]
        track_args: TrackArgs,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Insert and evaluate a Word formula field (=SUM/AVERAGE/COUNT/MIN/MAX(...)) in a table cell
    SetFormula {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based table index
        #[arg(long, default_value_t = 0)]
        table: usize,
        /// 0-based target row index
        #[arg(long)]
        row: usize,
        /// 0-based target column index
        #[arg(long)]
        col: usize,
        /// Word table formula expression (e.g. `=SUM(ABOVE)`, `=AVERAGE(B2:B5)`)
        #[arg(long)]
        expr: String,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Export a table to CSV, TSV, Markdown, or JSON
    ///
    /// Export a table to RFC-4180 CSV, TSV, Markdown, or JSON while normalizing merged cells (`gridSpan`/`vMerge`).
    Export {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based table index
        #[arg(long, default_value_t = 0)]
        table: usize,
        /// Output format (`csv`, `tsv`, `md`, or `json`; inferred from `--output` if omitted)
        #[arg(long)]
        format: Option<String>,
        /// Write exported table to this file instead of stdout
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Create and insert a styled table from a CSV or TSV file
    ///
    /// Create and insert a styled `<w:tbl>` table from an RFC-4180 CSV or TSV file.
    FromCsv {
        /// Path to `.docx` file
        file: PathBuf,
        /// Path to source RFC-4180 CSV or TSV file
        #[arg(long)]
        csv: PathBuf,
        /// Insert table after this paragraph selector or anchor (appends to body end if omitted)
        #[arg(long)]
        after: Option<String>,
        /// Table border preset (`three-line`, `apa`, `ieee`, or `grid`)
        #[arg(long)]
        preset: Option<String>,
        /// Mark the first CSV row as a repeating header row
        ///
        /// Adds `<w:tblHeader/>` to the first row so it repeats across page breaks.
        #[arg(long)]
        has_header: bool,
        /// Single-character field delimiter (defaults to tab for `.tsv`, comma otherwise)
        #[arg(long)]
        delimiter: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Convert a table to body paragraphs in reading order
    ConvertToText {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based table index to convert to body paragraphs
        #[arg(long, default_value_t = 0)]
        table: usize,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ReviewCmd {
    /// Summarize Track Changes and comments
    Stats {
        /// Path to `.docx` file
        file: PathBuf,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// List every Track Changes revision with id, kind, author, date, paragraph, and text
    List {
        /// Path to .docx file
        file: PathBuf,
        /// Target OOXML part (`body`, `all`, `footnotes`, `endnotes`, `header1`, `footer1`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        #[command(flatten)]
        scope: ScopeFilterArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Selectively accept revisions by --id or --author
    Accept {
        /// Path to `.docx` file
        file: PathBuf,
        /// Track Changes revision `w:id` values to accept (comma-separated or repeated)
        #[arg(long = "id", value_delimiter = ',')]
        ids: Vec<String>,
        /// Accept all Track Changes revisions by this `w:author`
        #[arg(long)]
        author: Option<String>,
        /// Target OOXML part (`body`, `all`, `footnotes`, `endnotes`, `header1`, `footer1`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Selectively reject revisions by --id or --author (or --all)
    Reject {
        /// Path to `.docx` file
        file: PathBuf,
        /// Track Changes revision `w:id` values to reject (comma-separated or repeated)
        #[arg(long = "id", value_delimiter = ',')]
        ids: Vec<String>,
        /// Reject all Track Changes revisions by this `w:author`
        #[arg(long)]
        author: Option<String>,
        /// Reject all Track Changes revisions in the target scope
        #[arg(long)]
        all: bool,
        /// Target OOXML part (`body`, `all`, `footnotes`, `endnotes`, `header1`, `footer1`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Accept all revisions (or simulate with --dry-run to catch orphan math and spacing bugs)
    AcceptAll {
        /// Path to `.docx` file
        file: PathBuf,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Also strip all reviewer comments while accepting revisions
        #[arg(long)]
        strip_comments: bool,
        /// Target OOXML part (`body`, `all`, `footnotes`, `endnotes`, `header1`, `footer1`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Reject all Track Changes revisions (restores deletions/snapshots, removes insertions/moves)
    RejectAll {
        /// Path to `.docx` file
        file: PathBuf,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Target OOXML part (`body`, `all`, `footnotes`, `endnotes`, `header1`, `footer1`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Summarize Track Changes revisions per author (counts, word deltas, paragraph hotspots)
    Summary {
        /// Path to `.docx` file
        file: PathBuf,
        /// Filter revision summary to a specific `w:author`
        #[arg(long)]
        author: Option<String>,
        /// Summary output format (`md` or `json`)
        #[arg(long)]
        format: Option<String>,
        /// Target OOXML part (`body`, `all`, `footnotes`, `endnotes`, `header1`, `footer1`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// 3-way merge non-conflicting co-author Track Changes and comments
    MergeFeedback {
        /// Common ancestor `.docx` file
        #[arg(long)]
        base: PathBuf,
        /// Target `.docx` receiving non-conflicting co-author edits
        #[arg(long)]
        into: PathBuf,
        /// Co-author `.docx` whose Track Changes and comments are merged
        #[arg(long)]
        from: PathBuf,
        /// Output path for the merged `.docx`
        #[arg(short, long)]
        output: PathBuf,
        /// Merge reviewer comments only without importing Track Changes
        #[arg(long)]
        comments_only: bool,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Export a clean submission-ready .docx from a tracked manuscript without modifying the source
    ExportClean {
        /// Path to `.docx` file
        file: PathBuf,
        /// Output path for the clean submission-ready `.docx`
        #[arg(short, long)]
        output: PathBuf,
        /// Remove hidden `<w:vanish/>` text runs (default `true`)
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        strip_hidden: bool,
        /// Remove all reviewer comments and comment anchors (default `true`)
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        strip_comments: bool,
        /// Normalize temporary review highlight/font colors to standard auto black
        #[arg(long)]
        normalize_review_colors: bool,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum CommentsCmd {
    /// List comments from word/comments.xml (with paragraph index, anchored text, resolved & parentId)
    List {
        /// Path to `.docx` file
        file: PathBuf,
        /// Show only unresolved comments (`done="0"`)
        #[arg(long)]
        unresolved_only: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Add a comment (or reply) anchored to a paragraph, multi-paragraph range, or target substring
    Add {
        /// Path to `.docx` file
        file: PathBuf,
        /// Target paragraph selector (`p3`, `id:<paraId>`, or `bm:<name>`)
        #[arg(long)]
        para: Option<String>,
        /// Optional end paragraph selector for a multi-paragraph comment span
        #[arg(long)]
        end_para: Option<String>,
        /// Target paragraph by unique substring
        #[arg(long)]
        anchor: Option<String>,
        /// Exact substring within the paragraph to anchor the comment range around
        #[arg(long)]
        target_text: Option<String>,
        /// Comment body text
        #[arg(long)]
        text: String,
        /// Comment author name (`w:author`; defaults to configured wordx author)
        #[arg(long)]
        author: Option<String>,
        /// Comment author initials (`w:initials`)
        #[arg(long)]
        initials: Option<String>,
        /// Parent comment `w:id` when adding a threaded reply
        #[arg(long)]
        reply_to: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Mark a comment resolved (or --reopen to mark unresolved) in commentsExtended.xml
    Resolve {
        /// Path to `.docx` file
        file: PathBuf,
        /// Target comment `w:id`
        #[arg(long)]
        id: String,
        /// Mark the comment unresolved instead of resolved
        #[arg(long)]
        reopen: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Selectively delete a comment by ID (optionally cascading to descendant replies)
    Delete {
        /// Path to `.docx` file
        file: PathBuf,
        /// Target comment `w:id` to delete
        #[arg(long)]
        id: String,
        /// Also delete all descendant reply comments in the thread
        #[arg(long)]
        cascade: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Strip all comment anchors, references, and comments.xml parts cleanly
    Strip {
        /// Path to `.docx` file
        file: PathBuf,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
    },
    /// Export threaded reviewer comments as Markdown, CSV, or JSON for Response-to-Reviewers workflows
    Export {
        /// Path to `.docx` file
        file: PathBuf,
        /// Export format (`md`, `csv`, or `json`; inferred from `--output` if omitted)
        #[arg(long)]
        format: Option<String>,
        /// Include resolved comments in the export (default `true`)
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        include_resolved: bool,
        /// Filter exported threads to comments by this author
        #[arg(long)]
        author: Option<String>,
        /// Write exported comment threads to this file instead of stdout
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum CiteCmd {
    /// List detected citation fields in a .docx file, or filtered Zotero/bib library entries
    List {
        /// Path to `.docx` file (omit when browsing `--db` or `--bib` library entries)
        file: Option<PathBuf>,
        /// Explicit path to Zotero SQLite database (`zotero.sqlite`)
        #[arg(long)]
        db: Option<PathBuf>,
        /// External `.bib`, `.ris`, or CSL-JSON file to list entries from
        #[arg(long)]
        bib: Option<PathBuf>,
        /// Zotero library filter (`libraryID`, `groupID`, group name, or `user`/`personal`)
        #[arg(long, alias = "group")]
        library: Option<String>,
        /// List available Zotero libraries and exit
        #[arg(long)]
        list_libraries: bool,
        /// Filter Zotero items by collection name or key
        #[arg(long)]
        collection: Option<String>,
        /// Include items from child subcollections under `--collection`
        #[arg(long)]
        recursive: bool,
        /// Filter items by Zotero tag(s) (comma-separated or repeated)
        #[arg(long = "tag", value_delimiter = ',')]
        tags: Vec<String>,
        /// Filter items by CSL/Zotero item type(s) (comma-separated or repeated, e.g. `journalArticle`)
        #[arg(long = "type", value_delimiter = ',')]
        item_types: Vec<String>,
        /// Maximum number of library entries to return (default `50`)
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Validate every citation payload (Zotero JSON escapes, EndNote XML, field balance)
    Validate {
        /// Path to `.docx` file
        file: PathBuf,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Deep cross-part citation audit (duplicates, orphan fldChars, Track Changes, prefs, missing/stale/uncited, language & bibliography cross-check)
    Audit {
        /// Path to `.docx` file
        file: PathBuf,
        /// Explicit path to Zotero SQLite database (`zotero.sqlite`)
        #[arg(long)]
        db: Option<PathBuf>,
        /// External `.bib` or `.ris` reference file (mutually exclusive with `--db` / `--collection`)
        #[arg(long)]
        bib: Option<PathBuf>,
        /// Zotero collection name or key for uncited-item audit
        #[arg(long)]
        collection: Option<String>,
        /// Zotero library filter (`libraryID`, `groupID`, group name, or `user`/`personal`)
        #[arg(long, alias = "group")]
        library: Option<String>,
        /// Check live Zotero DB URIs against embedded itemData for language/original-*/author drift (`ZOTERO_DB_URI_DRIFT`)
        #[arg(long)]
        check_db_uri_drift: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Surgically repair broken Zotero RTF escapes, duplicate citationIDs, empty/desynced display runs, Track Changes hazards, and ZOTERO_PREF_* chunks
    Repair {
        /// Path to `.docx` file
        file: PathBuf,
        /// Unwrap Track Changes wrappers (`<w:ins>`/`<w:del>`) corrupting citation field boundaries
        #[arg(long)]
        unwrap_track_hazards: bool,
        /// Harden `Bibliography` / `ZoteroBibliography` styles during repair
        #[arg(long)]
        harden_bib_style: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Convert dynamic citation/bibliography fields to static text for journal submission
    Unlink {
        /// Path to `.docx` file
        file: PathBuf,
        /// Output path for the unlinked `.docx`
        #[arg(short, long)]
        output: PathBuf,
        /// Field kinds to unlink (`all`, `zotero`, `endnote`, or `bibliography`)
        #[arg(long, default_value = "all")]
        kinds: String,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Inspect discovered Zotero SQLite database path and item counts (read-only)
    DbInfo {
        /// Explicit path to Zotero SQLite database (`zotero.sqlite`)
        #[arg(long)]
        db: Option<PathBuf>,
        /// Include per-library breakdown in the DB report
        #[arg(long)]
        list_libraries: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Search local Zotero SQLite, Better BibTeX JSON-RPC (--bbt), or external .bib/.ris/.json file (read-only)
    Search {
        /// Search query matching title, author, DOI, year, or citation key (empty lists recent items)
        #[arg(default_value = "")]
        query: String,
        /// Maximum number of matching references to return (default `10`)
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Explicit path to Zotero SQLite database (`zotero.sqlite`)
        #[arg(long)]
        db: Option<PathBuf>,
        /// External `.bib`, `.ris`, or CSL-JSON reference file to search
        #[arg(long)]
        bib: Option<PathBuf>,
        /// Query a running Better BibTeX JSON-RPC endpoint instead of SQLite
        #[arg(long)]
        bbt: bool,
        /// Custom Better BibTeX JSON-RPC URL (default `http://127.0.0.1:23119/better-bibtex/json-rpc`)
        #[arg(long)]
        bbt_url: Option<String>,
        /// Zotero library filter (`libraryID`, `groupID`, group name, or `user`/`personal`)
        #[arg(long, alias = "group")]
        library: Option<String>,
        /// List available Zotero libraries and exit
        #[arg(long)]
        list_libraries: bool,
        /// Filter search to a Zotero collection name or key
        #[arg(long)]
        collection: Option<String>,
        /// Include items from child subcollections under `--collection`
        #[arg(long)]
        recursive: bool,
        /// Filter search by Zotero tag(s) (comma-separated or repeated)
        #[arg(long = "tag", value_delimiter = ',')]
        tags: Vec<String>,
        /// Filter search by CSL/Zotero item type(s) (comma-separated or repeated)
        #[arg(long = "type", value_delimiter = ',')]
        item_types: Vec<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Inject a live Zotero CSL field, yellow placeholder, or EndNote temporary citation
    Inject(Box<CiteInjectArgs>),
    /// Pre-insert an offline ADDIN ZOTERO_BIBL field and mark hasBibliography="1"
    BibInit {
        /// Path to `.docx` file
        file: PathBuf,
        /// Insert `ADDIN ZOTERO_BIBL` bibliography block after this paragraph selector or anchor
        #[arg(long)]
        after: Option<String>,
        /// CSL style slug or URI to configure in `ZOTERO_PREF_*`
        #[arg(long)]
        style: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Append or remove keys inside an existing ADDIN ZOTERO_ITEM citation field
    Edit {
        /// Path to .docx file
        file: PathBuf,
        /// Target Zotero field index (0-based) or `citationID`
        #[arg(long)]
        field: String,
        /// Zotero item keys to append (comma-separated or repeated)
        #[arg(long = "append-keys", value_delimiter = ',')]
        append_keys: Vec<String>,
        /// Zotero item keys to remove from this field (comma-separated or repeated)
        #[arg(long = "remove-keys", value_delimiter = ',')]
        remove_keys: Vec<String>,
        /// Locator label (`page`, `chapter`, `figure`, etc.)
        #[arg(long)]
        label: Option<String>,
        /// Locator value (e.g. `42` or `12-18`)
        #[arg(long)]
        locator: Option<String>,
        /// Text prefix inside the citation
        #[arg(long)]
        prefix: Option<String>,
        /// Text suffix inside the citation
        #[arg(long)]
        suffix: Option<String>,
        /// Suppress author name in formatted citation
        #[arg(long)]
        suppress_author: bool,
        /// JSON array of per-item `{ key, locator, label, prefix, suffix, suppress_author }` specs
        #[arg(long)]
        item_specs: Option<String>,
        /// JSON object of citation item attributes to update
        #[arg(long)]
        update_attrs: Option<String>,
        /// Explicit path to Zotero SQLite database (`zotero.sqlite`)
        #[arg(long)]
        db: Option<PathBuf>,
        /// External `.bib` or `.ris` reference file
        #[arg(long)]
        bib: Option<PathBuf>,
        /// Zotero library filter (`libraryID`, `groupID`, group name, or `user`/`personal`)
        #[arg(long, alias = "group")]
        library: Option<String>,
        /// Allow deleting the entire citation field when removing its last remaining item
        #[arg(long)]
        allow_delete: bool,
        #[command(flatten)]
        commit: CommitArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Remove whole Zotero citation fields or specific item keys across body, footnotes, and endnotes
    Remove {
        /// Path to .docx file
        file: PathBuf,
        /// Target citation field indices (`0`) or `citationID`s to remove completely (comma-separated or repeated)
        #[arg(long = "field", value_delimiter = ',')]
        fields: Vec<String>,
        /// Item keys to strip from matching citations (comma-separated or repeated; deletes empty fields)
        #[arg(long = "key", value_delimiter = ',')]
        keys: Vec<String>,
        #[command(flatten)]
        track_args: TrackArgs,
        /// Skip renumbering/updating remaining citation previews after removal
        #[arg(long)]
        no_sync_previews: bool,
        /// Keep surrounding whitespace untouched instead of collapsing double spaces or space before punctuation
        #[arg(long)]
        no_trim_whitespace: bool,
        /// Preview style when updating remaining citations (`nature`, `author-year`, `gbt7714-numeric`, `gbt7714-author-year`, `ieee`, `apa7`)
        #[arg(long)]
        style: Option<String>,
        #[command(flatten)]
        commit: CommitArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Recompute offline Zotero display labels (nature, author-year, gbt7714-numeric, gbt7714-author-year, ieee, apa7)
    SyncPreview {
        /// Path to `.docx` file
        file: PathBuf,
        /// Built-in preview style (`nature`, `author-year`, `gbt7714-numeric`, `gbt7714-author-year`, `ieee`, or `apa7`)
        #[arg(long, default_value = "nature")]
        style_mode: String,
        /// Optional path to a .csl file or installed CSL style slug/alias to evaluate via CSL 1.0.2 engine
        #[arg(long)]
        csl: Option<String>,
        /// Optional Zotero styles directory used to resolve CSL slugs or dependent style parents
        #[arg(long)]
        styles_dir: Option<PathBuf>,
        /// Also regenerate the `ADDIN ZOTERO_BIBL` bibliography paragraphs
        #[arg(long)]
        with_bib: bool,
        /// Emit bilingual parallel formatting cues where applicable
        #[arg(long)]
        bilingual: bool,
        /// Author surname casing in bibliography previews (`upper` or `title`)
        #[arg(long, default_value = "upper")]
        author_case: String,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Surgically sync embedded Zotero itemData fields from CSL-JSON and optionally detach stale live DB URIs
    SyncItemdata {
        /// Path to `.docx` file
        file: PathBuf,
        /// Path to CSL-JSON file (top-level array `[...]` or `{"items": [...]}` object, BOM-aware)
        #[arg(long)]
        from_json: Option<PathBuf>,
        /// Rewrite live Zotero DB URIs on synced items to local detached URIs (`users/local/0/items/<KEY>`)
        #[arg(long)]
        detach_stale_uris: bool,
        /// Specific item IDs, keys, or full URIs to detach (comma-separated or repeated)
        #[arg(long, value_delimiter = ',')]
        detach_uris: Vec<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Export embedded Zotero (itemData) and EndNote (`<record>`) references to .bib, .ris, or CSL-JSON
    ExportBib {
        /// Path to `.docx` file
        file: PathBuf,
        /// Write exported bibliography to this file instead of stdout
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Export format (`bib`, `ris`, or `json` CSL-JSON; inferred from `--output` if omitted)
        #[arg(long)]
        format: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Convert temporary {Author, Year} or `[@key]` markers into live Zotero CSL fields
    UpgradeTemp {
        /// Path to `.docx` file
        file: PathBuf,
        /// Explicit path to Zotero SQLite database (`zotero.sqlite`)
        #[arg(long)]
        db: Option<PathBuf>,
        /// External `.bib` or `.ris` reference file
        #[arg(long)]
        bib: Option<PathBuf>,
        /// Zotero library filter (`libraryID`, `groupID`, group name, or `user`/`personal`)
        #[arg(long, alias = "group")]
        library: Option<String>,
        /// Format upgraded citation display runs as superscript (`true` or `false`; default `false`)
        #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
        superscript: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Conservatively relink unlinked plain-text citations ((Author, Year) or `[1]`) to live Zotero CSL fields
    Relink {
        /// Path to `.docx` file
        file: PathBuf,
        /// Explicit path to Zotero SQLite database (`zotero.sqlite`)
        #[arg(long)]
        db: Option<PathBuf>,
        /// External `.bib` or `.ris` reference file
        #[arg(long)]
        bib: Option<PathBuf>,
        /// Zotero library filter (`libraryID`, `groupID`, group name, or `user`/`personal`)
        #[arg(long, alias = "group")]
        library: Option<String>,
        /// Citation preview style for relinked fields (`nature`, `author-year`, `gbt7714-numeric`, `gbt7714-author-year`, `ieee`, `apa7`)
        #[arg(long)]
        style: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Convert EndNote ADDIN EN.CITE fields into {Author, Year #RecNum} temporary markers
    UnformatEndnote {
        /// Path to `.docx` file
        file: PathBuf,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Inspect or update Zotero document preferences (ZOTERO_PREF_*) in docProps/custom.xml
    Prefs {
        #[command(subcommand)]
        action: CitePrefsCmd,
    },
    /// Discover, search, inspect, and install local Zotero .csl styles and built-in journal aliases
    Styles {
        #[command(subcommand)]
        action: CiteStylesCmd,
    },
    /// Import .bib/.ris/CSL-JSON references into local Zotero Desktop via Connector API
    Import {
        /// One or more `.bib`, `.ris`, or CSL-JSON files to import into Zotero Desktop
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Target Zotero collection name or key to add imported items into
        #[arg(long)]
        collection: Option<String>,
        /// Tag(s) to attach to all imported items (comma-separated or repeated)
        #[arg(long = "tag", value_delimiter = ',')]
        tags: Vec<String>,
        /// Explicit path to Zotero SQLite database (`zotero.sqlite`) for duplicate detection
        #[arg(long)]
        db: Option<PathBuf>,
        /// Target Zotero library (`libraryID`, `groupID`, group name, or `user`/`personal`)
        #[arg(long, alias = "group")]
        library: Option<String>,
        /// Override Zotero Connector HTTP port (default `23119`)
        #[arg(long)]
        port: Option<u16>,
        /// Skip items already present in the target Zotero library by DOI/title (default `true`)
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        skip_duplicates: bool,
        /// Split unspaced CJK full author names into family/given name parts
        #[arg(long)]
        split_cjk_names: bool,
        /// Auto-populate CSL `language` (`en` or `zh`) from title script
        #[arg(long)]
        auto_language: bool,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// One-shot journal citation style switch (ZOTERO_PREF_* + CSL check + offline preview + optional bib sync)
    SwitchStyle {
        /// Path to `.docx` file
        file: PathBuf,
        /// Target CSL style slug, journal alias, `.csl` path, or style URI
        #[arg(long)]
        style: String,
        /// BCP-47 CSL locale override (e.g. `en-US`, `zh-CN`)
        #[arg(long)]
        locale: Option<String>,
        /// Recompute offline citation previews after updating `ZOTERO_PREF_*` (default `true`)
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        sync_preview: bool,
        /// Also regenerate `ADDIN ZOTERO_BIBL` bibliography paragraphs
        #[arg(long)]
        with_bib: bool,
        /// Initialize `ADDIN ZOTERO_BIBL` after this paragraph selector/anchor if missing
        #[arg(long)]
        init_bib_after: Option<String>,
        /// Explicit Zotero styles directory for local `.csl` lookup or install
        #[arg(long)]
        styles_dir: Option<PathBuf>,
        /// Download missing `.csl` style automatically from remote repository
        #[arg(long)]
        auto_fetch: bool,
        /// Remote CSL repository source (`zotero`, `csl-cn`, or custom config source)
        #[arg(long)]
        source: Option<String>,
        /// Custom base URL for fetching missing `.csl` files
        #[arg(long)]
        repo_url: Option<String>,
        /// Allow plain `http://` URLs when fetching remote `.csl` files (default requires HTTPS)
        #[arg(long)]
        allow_http: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Merge adjacent or explicitly selected Zotero CSL citation fields within the same paragraph
    Merge {
        /// Path to `.docx` file
        file: PathBuf,
        /// Specific Zotero citation indices (`0,1`) or `citationID`s to merge (comma-separated or repeated)
        #[arg(long = "fields", value_delimiter = ',')]
        fields: Vec<String>,
        /// Automatically merge adjacent citation fields separated only by whitespace/punctuation
        #[arg(long)]
        adjacent: bool,
        /// Citation preview style used to re-render merged citation labels
        #[arg(long)]
        style_mode: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum CiteStylesCmd {
    /// List installed local Zotero .csl styles (or built-in journal alias catalog with --builtin-only)
    List {
        /// Filter by CSL `citation-format` (`numeric`, `author-date`, `note`, `label`, or `author`)
        #[arg(long)]
        format: Option<String>,
        /// Explicit Zotero styles directory path
        #[arg(long)]
        styles_dir: Option<PathBuf>,
        /// List built-in journal alias catalog instead of scanning installed `.csl` files
        #[arg(long)]
        builtin_only: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Search installed .csl styles and built-in journal aliases by keyword (or remote index with --remote)
    Search {
        /// Keyword or journal name substring to match
        query: String,
        /// Search remote CSL style index in addition to local styles
        #[arg(long)]
        remote: bool,
        /// Remote CSL repository source (`zotero`, `csl-cn`, or custom config source)
        #[arg(long)]
        source: Option<String>,
        /// Custom URL for the remote CSL style index JSON
        #[arg(long)]
        index_url: Option<String>,
        /// Allow plain `http://` URLs for remote index requests
        #[arg(long)]
        allow_http: bool,
        /// Explicit Zotero styles directory path
        #[arg(long)]
        styles_dir: Option<PathBuf>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Show metadata for a .csl file, installed style slug, Zotero URI, or journal alias
    Info {
        /// Path to `.csl` file, installed style slug, Zotero style URI, or journal alias
        style: String,
        /// Explicit Zotero styles directory path
        #[arg(long)]
        styles_dir: Option<PathBuf>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Validate a local .csl file header and atomically install it into Zotero styles directory
    Install {
        /// Path to local `.csl` file to validate and install
        csl_file: PathBuf,
        /// Destination Zotero styles directory (auto-detected if omitted)
        #[arg(long)]
        styles_dir: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Fetch a remote .csl style from Zotero Style Repository, csl-cn, custom repo URL, or direct URL
    Fetch {
        /// CSL style slug, journal alias, or direct `.csl` URL to fetch
        slug_or_url: String,
        /// Remote CSL repository source (`zotero`, `csl-cn`, or custom config source)
        #[arg(long)]
        source: Option<String>,
        /// Custom base repository URL for resolving style slugs
        #[arg(long)]
        repo_url: Option<String>,
        /// Allow plain `http://` URLs when fetching remote `.csl` files
        #[arg(long)]
        allow_http: bool,
        /// Destination Zotero styles directory (auto-detected if omitted)
        #[arg(long)]
        styles_dir: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Safely remove an installed .csl style by slug from the local styles directory
    Remove {
        /// Installed style slug (filename without `.csl`) to remove
        slug: String,
        /// Zotero styles directory path (auto-detected if omitted)
        #[arg(long)]
        styles_dir: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum CitePrefsCmd {
    /// Read ZOTERO_PREF_* document preferences and customXml metadata
    Get {
        /// Path to `.docx` file
        file: PathBuf,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Update ZOTERO_PREF_* style, locale, fieldType, noteType, and boolean flags
    Set {
        /// Path to `.docx` file
        file: PathBuf,
        /// CSL style slug or URI stored in `ZOTERO_PREF_*`
        #[arg(long)]
        style: Option<String>,
        /// BCP-47 CSL locale (e.g. `en-US`, `zh-CN`)
        #[arg(long)]
        locale: Option<String>,
        /// Set `hasBibliography` flag (`true` or `false`)
        #[arg(long)]
        has_bibliography: Option<bool>,
        /// Set `delayCitationUpdates` preference (`true` or `false`)
        #[arg(long)]
        delay_citation_updates: Option<bool>,
        /// Set `automaticJournalAbbreviations` preference (`true` or `false`)
        #[arg(long)]
        automatic_journal_abbreviations: Option<bool>,
        /// Embed reference `itemData` inside document (`storeReferences`: `true` or `false`)
        #[arg(long)]
        store_references: Option<bool>,
        /// Zotero citation storage type (`Field` or `Bookmark`)
        #[arg(long)]
        field_type: Option<String>,
        /// Zotero note placement (`0` for footnotes, `1` for endnotes)
        #[arg(long)]
        note_type: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum FigureCmd {
    /// List DrawingML figures with paragraph index, rId, media target, and dimensions
    List {
        /// Path to `.docx` file
        file: PathBuf,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Replace an existing figure's image binary while preserving aspect ratio (supports PNG/JPEG)
    Replace {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based figure index from `wordx figure list`
        #[arg(long)]
        figure: usize,
        /// Path to replacement image file (PNG or JPEG)
        #[arg(long)]
        image: PathBuf,
        /// Override target display width in centimeters (preserves aspect ratio if height omitted)
        #[arg(long)]
        width_cm: Option<f64>,
        /// Override target display height in centimeters (preserves aspect ratio if width omitted)
        #[arg(long)]
        height_cm: Option<f64>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Insert a new DrawingML figure (full 4-piece package wiring) after a paragraph
    Insert {
        /// Path to .docx file
        file: PathBuf,
        /// Path to source image file (PNG, JPEG, or SVG)
        #[arg(long)]
        image: PathBuf,
        /// Anchor paragraph selector (`p3`, `id:HEX`, or `bm:NAME`)
        #[arg(long)]
        para: Option<String>,
        /// Anchor paragraph by unique substring
        #[arg(long)]
        anchor: Option<String>,
        /// Target image width in centimeters (preserves aspect ratio if height omitted)
        #[arg(long)]
        width_cm: Option<f64>,
        /// Target image height in centimeters (preserves aspect ratio if width omitted)
        #[arg(long)]
        height_cm: Option<f64>,
        /// Optional caption text inserted immediately below the figure
        #[arg(long)]
        caption: Option<String>,
        /// Alt-text (`descr`) attached to `<wp:docPr>`
        #[arg(long)]
        descr: Option<String>,
        /// Drawing wrap mode (`inline`, `top-bottom`, `square`, `tight`, `through`, `behind`, `in-front`)
        #[arg(long, default_value = "inline")]
        wrap: String,
        /// Horizontal alignment (`left`, `center`, `right`) for both inline `<w:jc>` and floating `<wp:align>`
        #[arg(long)]
        align: Option<String>,
        /// Legacy alias for `--align` (defaults to `center` if neither `--align` nor `--h-align` is set)
        #[arg(long, conflicts_with = "align")]
        h_align: Option<String>,
        /// Requested drawing name (`<wp:docPr name="...">`); auto-deduplicated (`name_2`, ...) across parts
        #[arg(long)]
        name: Option<String>,
        /// Do not add `<w:keepNext/>` on the figure paragraph when `--caption` is present
        #[arg(long)]
        no_keep_with_caption: bool,
        /// Style ID or name applied to the inserted caption paragraph (defaults to `Caption` style if defined)
        #[arg(long)]
        caption_style: Option<String>,
        /// Latin font family for the caption run
        #[arg(long)]
        caption_font: Option<String>,
        /// East Asia font family for the caption run
        #[arg(long)]
        caption_font_ea: Option<String>,
        /// Caption font size (e.g. `10pt` or `五号`)
        #[arg(long)]
        caption_size: Option<String>,
        /// Force caption bold (`--caption-bold` or `--caption-bold=false`)
        #[arg(
            long,
            action = clap::ArgAction::Set,
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "true"
        )]
        caption_bold: Option<bool>,
        /// Force caption italic (`--caption-italic` or `--caption-italic=false`)
        #[arg(
            long,
            action = clap::ArgAction::Set,
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "true"
        )]
        caption_italic: Option<bool>,
        /// Caption paragraph alignment (`left`, `center`, `right`, `justify`, `distribute`)
        #[arg(long)]
        caption_align: Option<String>,
        #[command(flatten)]
        commit: CommitArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Collision-free simultaneous renumbering of Figure/Fig. citations in prose and captions
    Renumber {
        /// Path to `.docx` file
        file: PathBuf,
        /// First figure number to shift (inclusive)
        #[arg(long)]
        from: Option<usize>,
        /// Signed integer offset applied to figure numbers >= `--from` (e.g. `1` or `-1`)
        #[arg(long, allow_hyphen_values = true)]
        delta: Option<isize>,
        /// Explicit old-to-new figure number mapping (e.g. `3->4,4->3` or `3:4,4:3`)
        #[arg(long)]
        map: Option<String>,
        /// Sibling `.docx` files whose cross-references to these figures should also be updated
        #[arg(long = "cross-docs", num_args = 1..)]
        cross_docs: Vec<PathBuf>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Emit Word Track Changes (`<w:ins>` / `<w:del>`) instead of silent edits
        #[arg(long)]
        track: bool,
        /// Author name recorded on Track Changes elements (defaults to configured wordx author)
        #[arg(long)]
        author: Option<String>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Auto-sync figure numbers (supports Fig. 1, fig1, Fig. S1, 图1-2, bilingual captions, ranges & lists)
    Sync {
        #[command(flatten)]
        args: XrefSyncArgs,
    },
    /// Physically delete/reorder figure+caption blocks (e.g. --delete 1-2 or --delete 4) and auto-sync all cross-references
    Reorder {
        #[command(flatten)]
        args: XrefReorderArgs,
    },
    /// Upgrade plain-text figure captions & prose mentions into Word native bookmarks + SEQ/REF fields
    Link {
        #[command(flatten)]
        args: XrefLinkArgs,
    },
    /// Edit DrawingML figure properties (alt-text, title, width/height/scale, wrap, alignment)
    Props {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based figure index from `wordx figure list` (alias `--figure`)
        #[arg(long, alias = "figure")]
        index: Option<usize>,
        /// Target figure relationship ID (e.g. `rId7`) as an alternative to `--index`
        #[arg(long)]
        rid: Option<String>,
        /// Insert or replace caption text associated with the figure
        #[arg(long)]
        caption: Option<String>,
        /// Set `<wp:docPr descr="...">` alt-text description
        #[arg(long)]
        descr: Option<String>,
        /// Set `<wp:docPr title="...">` figure title
        #[arg(long)]
        title: Option<String>,
        /// Target width in centimeters
        #[arg(long)]
        width_cm: Option<f64>,
        /// Target width in points
        #[arg(long)]
        width_pt: Option<f64>,
        /// Target width in inches
        #[arg(long)]
        width_in: Option<f64>,
        /// Target height in centimeters
        #[arg(long)]
        height_cm: Option<f64>,
        /// Uniform scale multiplier relative to current dimensions (e.g. `0.8`)
        #[arg(long)]
        scale: Option<f64>,
        /// Allow figure dimensions wider than the page printable text width
        #[arg(long)]
        allow_overflow: bool,
        /// Drawing wrap mode (`inline`, `top-bottom`, `square`, `tight`, `through`, `behind`, `in-front`)
        #[arg(long)]
        wrap: Option<String>,
        /// Horizontal alignment (`left`, `center`, or `right`; alias `--h-align`)
        #[arg(long, alias = "h-align")]
        align: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Audit embedded figures for DPI, PNG alpha transparency, aspect distortion, missing alt-text, margin overflow, and --source-dir SHA-256 staleness
    Audit {
        /// Path to `.docx` file
        file: PathBuf,
        /// Directory of source figure assets to verify SHA-256 freshness against embedded media
        #[arg(long)]
        source_dir: Option<PathBuf>,
        /// Minimum acceptable effective DPI threshold (default `300.0`)
        #[arg(long, default_value_t = 300.0)]
        min_dpi: f64,
        /// Flag PNG figures containing non-opaque alpha transparency channels
        #[arg(long)]
        require_opaque: bool,
        /// Proportionally shrink figures exceeding printable page width to fit within margins
        #[arg(long)]
        fix_overflow: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum XrefCmd {
    /// List native Word SEQ and REF cross-reference fields
    List {
        /// Path to `.docx` file
        file: PathBuf,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Recompute native Word SEQ/REF/PAGEREF and TOC/TOF/LOT display text (quiet-open by default)
    Sync(XrefFieldSyncArgs),
}

#[derive(Subcommand)]
enum EqCmd {
    /// Auto-sync equation numbers across equation blocks and prose mentions
    ///
    /// Auto-sync equation numbers 1..N (or chapter-numbered e.g. `#(1-2)` / `式(1-2)`) across `<m:eqArr>` and prose mentions.
    Sync(EqSyncArgs),
    /// Link equation blocks and prose Eq. (N) / 式(1-2) mentions into bookmarks + SEQ/REF fields
    Link {
        /// Path to `.docx` file
        file: PathBuf,
        /// Equation numbering mode (`auto`, `flat`, or `chapter`)
        #[arg(long)]
        numbering: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum FootnoteCmd {
    /// List footnotes (or --endnote for endnotes) with paragraph reference index
    List {
        /// Path to `.docx` file
        file: PathBuf,
        /// List endnotes (`word/endnotes.xml`) instead of footnotes
        #[arg(long)]
        endnote: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Add a footnote (or --endnote) anchored to a paragraph or after --after text
    Add {
        /// Path to `.docx` file
        file: PathBuf,
        /// Anchor paragraph selector (`p3`, `id:<paraId>`, or `bm:<name>`)
        #[arg(long)]
        para: Option<String>,
        /// Anchor paragraph by unique substring
        #[arg(long)]
        anchor: Option<String>,
        /// Insert note reference immediately after this substring in the anchor paragraph
        #[arg(long)]
        after: Option<String>,
        /// Text content of the new footnote or endnote
        #[arg(long)]
        text: String,
        /// Insert an endnote instead of a footnote
        #[arg(long)]
        endnote: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Delete a footnote (or --endnote) by numeric ID
    Delete {
        /// Path to `.docx` file
        file: PathBuf,
        /// Numeric `w:id` of the footnote or endnote to delete
        #[arg(long)]
        id: u64,
        /// Target `word/endnotes.xml` instead of `word/footnotes.xml`
        #[arg(long)]
        endnote: bool,
        /// Allow deleting a note that contains live Zotero/EndNote citation fields
        #[arg(long)]
        allow_citation_delete: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Migrate footnotes <-> endnotes with collision-free IDs (preserving citations & formatting)
    Convert {
        /// Path to `.docx` file
        file: PathBuf,
        /// Single numeric note `w:id` to convert
        #[arg(long)]
        id: Option<u64>,
        /// Convert all notes of the source kind
        #[arg(long)]
        all: bool,
        /// Destination note kind (`endnotes` or `footnotes`)
        #[arg(long)]
        to: String,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Configure <w:footnotePr> / <w:endnotePr> numbering restart, format, and start on a section or settings.xml
    Props {
        /// Path to `.docx` file
        file: PathBuf,
        /// Note kind to configure (`footnote` or `endnote`)
        #[arg(long, default_value = "footnote")]
        kind: String,
        /// 0-based section index (applies to document-level `word/settings.xml` if omitted)
        #[arg(long)]
        section: Option<usize>,
        /// Numbering restart rule (`continuous`, `each-sect`, or `each-page`)
        #[arg(long)]
        restart: Option<String>,
        /// Numbering format (`decimal`, `lowerRoman`, `upperRoman`, `lowerLetter`, `upperLetter`, or `chicago`)
        #[arg(long)]
        num_fmt: Option<String>,
        /// Starting note number (`<w:numStart>`)
        #[arg(long)]
        num_start: Option<u32>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum LinkCmd {
    /// List all hyperlinks and resolved URLs/anchors
    List {
        /// Path to `.docx` file
        file: PathBuf,
        /// Target OOXML part (`body`, `footnotes`, `endnotes`, `header1`, `footer1`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Wrap target text in a paragraph as an external hyperlink
    Add {
        /// Path to `.docx` file
        file: PathBuf,
        /// Target paragraph selector (`p3`, `id:<paraId>`, or `bm:<name>`)
        #[arg(long)]
        para: Option<String>,
        /// Target paragraph by unique substring
        #[arg(long)]
        anchor: Option<String>,
        /// Exact substring within the paragraph to wrap in a hyperlink (alias `--text`)
        #[arg(long, alias = "text")]
        target_text: String,
        /// External hyperlink target URI (e.g. `https://doi.org/...`)
        #[arg(long)]
        url: String,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Atomically update an external hyperlink target URL in part .rels and optional display text
    Update {
        /// Path to `.docx` file
        file: PathBuf,
        /// Replacement external target URL written to `.rels`
        #[arg(long)]
        new_url: String,
        /// Match hyperlink(s) whose current target equals this URL
        #[arg(long)]
        old_url: Option<String>,
        /// Match hyperlink by explicit relationship ID (e.g. `rId9`)
        #[arg(long)]
        r_id: Option<String>,
        /// Also update the visible hyperlink text when it matches `--old-url`
        #[arg(long)]
        update_text: bool,
        /// Explicit replacement display text for the updated hyperlink
        #[arg(long)]
        new_text: Option<String>,
        /// Target OOXML part (`body`, `footnotes`, `endnotes`, `header1`, `footer1`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
    },
    /// Validate all hyperlinks against part .rels
    Check {
        /// Path to `.docx` file
        file: PathBuf,
        /// Target OOXML part (`body`, `all`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ExportCmd {
    /// Export .docx to PDF via Word or headless LibreOffice
    Pdf {
        /// Path to `.docx` file
        file: PathBuf,
        /// Destination PDF file path
        #[arg(short, long)]
        output: PathBuf,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Render .docx or .pdf pages to PNG images at --dpi
    Pages {
        /// Path to source `.docx` or `.pdf` file
        file: PathBuf,
        /// Output directory for rendered page PNG files
        #[arg(long)]
        out_dir: PathBuf,
        /// Rasterization resolution in dots per inch (default `150`)
        #[arg(long, default_value_t = 150)]
        dpi: u32,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Export .docx to clean GFM Markdown (headings, lists, tables, OMML math, footnotes, comments, media)
    Md {
        /// Path to `.docx` file
        file: PathBuf,
        /// Write exported Markdown to this file instead of stdout
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Extract embedded images into this directory and rewrite Markdown image links
        #[arg(long)]
        extract_media: Option<PathBuf>,
        /// Revision view for Track Changes (`final`, `original`, or `markup`)
        #[arg(long, default_value = "final")]
        view: String,
        /// Prepend YAML frontmatter from document metadata (`core.xml`/`app.xml`)
        #[arg(long)]
        frontmatter: bool,
        /// Render reviewer comments inline as Markdown annotations
        #[arg(long)]
        include_comments: bool,
        /// Export only the section whose heading matches this substring
        #[arg(long)]
        section: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum MathCmd {
    /// Compile a LaTeX math expression (or `$...$` / `$$...$$`) into `<m:oMath>` / `<m:oMathPara>`
    Render {
        /// LaTeX expression (outer `$$...$$` selects display and `$...$` selects inline unless overridden)
        latex: String,
        /// Force display-mode (`<m:oMathPara>`) output regardless of outer delimiters
        #[arg(long, conflicts_with = "inline")]
        display: bool,
        /// Force inline-mode (`<m:oMath>`) output regardless of outer `$$...$$` delimiters
        #[arg(long, conflicts_with = "display")]
        inline: bool,
    },
    /// Insert a section-aware numbered display equation (tab stops or borderless 3-column table)
    InsertNumbered {
        /// Path to `.docx` file
        file: PathBuf,
        /// Insert equation paragraph after this paragraph selector or anchor
        #[arg(long)]
        after: Option<String>,
        /// Insert equation paragraph before this paragraph selector or anchor
        #[arg(long)]
        before: Option<String>,
        /// LaTeX math expression to compile into `<m:oMath>`
        #[arg(long)]
        latex: String,
        /// Custom equation number or bookmark label (e.g. `1` or `1-2`)
        #[arg(long)]
        label: Option<String>,
        /// Equation numbering layout (`tabs` for right-aligned tab stop, or `table` for 3-column borderless table)
        #[arg(long, default_value = "tabs")]
        layout: String,
        /// Use a native Word `SEQ Equation` field instead of a plain-text number
        #[arg(long)]
        seq: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// List `<m:oMath>` / `<m:oMathPara>` spans with index, paragraph location, display mode, and readable text
    List {
        /// Path to .docx file
        file: PathBuf,
        /// Target OOXML part (`body`, `footnotes`, `endnotes`, `header1`, `footer1`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        #[command(flatten)]
        scope: ScopeFilterArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Surgically replace an existing `<m:oMath>` / `<m:oMathPara>` span from LaTeX (with `W007`-safe `--track`)
    Replace {
        /// Path to .docx file
        file: PathBuf,
        /// Target OOXML part (`body`, `footnotes`, `endnotes`, `header1`, `footer1`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        /// Global 0-based math span index from `wordx math list`
        #[arg(long)]
        index: Option<usize>,
        /// Target paragraph selector (`p3`, `id:HEX`, or `bm:NAME`)
        #[arg(long)]
        para: Option<String>,
        /// 0-based equation index within `--para` (defaults to `0`)
        #[arg(long)]
        nth: Option<usize>,
        /// Match equation by readable text substring
        #[arg(long)]
        find: Option<String>,
        /// Replacement LaTeX expression (outer `$...$` / `$$...$$` stripped automatically; alias `--new`)
        #[arg(long, alias = "new")]
        latex: String,
        /// Force display-mode (`<m:oMathPara>`) output
        #[arg(long, conflicts_with = "inline")]
        display: bool,
        /// Force inline-mode (`<m:oMath>`) output
        #[arg(long, conflicts_with = "display")]
        inline: bool,
        #[command(flatten)]
        track_args: TrackArgs,
        #[command(flatten)]
        commit: CommitArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Surgically delete an existing `<m:oMath>` / `<m:oMathPara>` span (with `W007`-safe `--track`)
    Delete {
        /// Path to .docx file
        file: PathBuf,
        /// Target OOXML part (`body`, `footnotes`, `endnotes`, `header1`, `footer1`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        /// Global 0-based math span index from `wordx math list`
        #[arg(long)]
        index: Option<usize>,
        /// Target paragraph selector (`p3`, `id:HEX`, or `bm:NAME`)
        #[arg(long)]
        para: Option<String>,
        /// 0-based equation index within `--para` (defaults to `0`)
        #[arg(long)]
        nth: Option<usize>,
        /// Match equation by readable text substring
        #[arg(long)]
        find: Option<String>,
        #[command(flatten)]
        track_args: TrackArgs,
        #[command(flatten)]
        commit: CommitArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum FormatCmd {
    /// Inspect page margins, font/size/color distribution, and paragraph spacing
    Inspect {
        /// Path to .docx file
        file: PathBuf,
        /// Paragraph range (`p0..p10` or `p0-p10`)
        #[arg(long)]
        range: Option<String>,
        #[command(flatten)]
        scope: FormatScopeArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Surgically update fonts, sizes (pt or 小四/五号), colors, and styles (preserves OMML & Zotero)
    Text {
        /// Path to .docx file
        file: PathBuf,
        #[command(flatten)]
        scope: FormatScopeArgs,
        /// Include paragraphs inside tables when using --all (--para and --range already target table paragraphs)
        #[arg(long)]
        include_tables: bool,
        /// Paragraph range (`p0..p10` or `p0-p10`)
        #[arg(long)]
        range: Option<String>,
        /// Target a single paragraph by substring anchor
        #[arg(long)]
        anchor: Option<String>,
        /// Latin/ASCII font family (e.g. `Times New Roman`)
        #[arg(long)]
        font: Option<String>,
        /// East Asia font family (e.g. `宋体`, `黑体`)
        #[arg(long)]
        east_asia: Option<String>,
        /// Font size in points (`12pt`, `10.5`) or Chinese sizes (`小四`, `五号`)
        #[arg(long)]
        size: Option<String>,
        /// Hex RGB text color (`000000`, `#FF0000`, or `auto`)
        #[arg(long)]
        color: Option<String>,
        /// Set bold (`true` or `false`)
        #[arg(long, action = clap::ArgAction::Set)]
        bold: Option<bool>,
        /// Set italic (`true` or `false`)
        #[arg(long, action = clap::ArgAction::Set)]
        italic: Option<bool>,
        /// Set all-caps (`true`, `false`, or `none`)
        #[arg(long)]
        caps: Option<String>,
        /// Set underline (`single`, `double`, or `none`)
        #[arg(long)]
        underline: Option<String>,
        /// Set highlight color (`yellow`, `cyan`, or `none`)
        #[arg(long)]
        highlight: Option<String>,
        /// Strip explicit character spacing (<w:spacing>) and width scaling (<w:w>) from matched runs
        #[arg(long)]
        clear_char_spacing: bool,
        /// Synchronize font changes onto associated `word/numbering.xml` heading levels
        #[arg(long)]
        sync_numbering: bool,
        /// Package-wide exact font rename (`FROM=TO`) across body, styles, headers/footers, notes, and word/fontTable.xml
        #[arg(long)]
        replace_font: Option<String>,
        #[command(flatten)]
        track_args: TrackArgs,
        #[command(flatten)]
        commit: CommitArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Surgically update paragraph alignment, line spacing, indents, and style IDs
    Para {
        /// Path to .docx file
        file: PathBuf,
        #[command(flatten)]
        scope: FormatScopeArgs,
        /// Include paragraphs inside tables when using --all (--para and --range already target table paragraphs)
        #[arg(long)]
        include_tables: bool,
        /// Paragraph range (`p0..p10` or `p0-p10`)
        #[arg(long)]
        range: Option<String>,
        /// Target a single paragraph by substring anchor
        #[arg(long)]
        anchor: Option<String>,
        /// Paragraph horizontal alignment (`left`, `center`, `right`, `justify`, `distribute`)
        #[arg(long)]
        align: Option<String>,
        /// Line spacing (`1.5`, `24pt`, `exact:20pt`, or `atleast:20pt` / `>=20pt`)
        #[arg(long)]
        line_spacing: Option<String>,
        /// Space before paragraph (`0pt`, `12pt`, `240tw`, `1line`)
        #[arg(long)]
        space_before: Option<String>,
        /// Space after paragraph (`6pt`, `120tw`, `0.5line`)
        #[arg(long)]
        space_after: Option<String>,
        /// First-line indent (`2ch`, `0.5in`, `1.0cm`, `24pt`, `480tw`)
        #[arg(long, conflicts_with = "hanging")]
        first_line: Option<String>,
        /// Hanging indent (`2ch`, `0.5in`, `1.0cm`, `24pt`, `480tw`)
        #[arg(long, conflicts_with = "first_line")]
        hanging: Option<String>,
        /// Left indent (`0pt`, `2ch`, `720tw`)
        #[arg(long)]
        left_indent: Option<String>,
        /// Right indent (`0pt`, `2ch`, `720tw`)
        #[arg(long)]
        right_indent: Option<String>,
        /// Set paragraph style ID (`<w:pStyle>`)
        #[arg(long)]
        set_style: Option<String>,
        /// Keep paragraph with next paragraph (`<w:keepNext/>`)
        #[arg(long, action = clap::ArgAction::Set)]
        keep_next: Option<bool>,
        /// Keep lines of paragraph together on one page (`<w:keepLines/>`)
        #[arg(long, action = clap::ArgAction::Set)]
        keep_lines: Option<bool>,
        /// Insert page break before paragraph (`<w:pageBreakBefore/>`)
        #[arg(long, action = clap::ArgAction::Set)]
        page_break_before: Option<bool>,
        /// Enable/disable widow & orphan control (`<w:widowControl/>`)
        #[arg(long, action = clap::ArgAction::Set)]
        widow_control: Option<bool>,
        /// Auto-adjust spacing between Latin and CJK (`<w:autoSpaceDE>` / `<w:autoSpaceDN>`)
        #[arg(long, action = clap::ArgAction::Set)]
        auto_space_cjk: Option<bool>,
        /// Enable/disable CJK line-breaking rules (`<w:kinsoku/>`)
        #[arg(long, action = clap::ArgAction::Set)]
        kinsoku: Option<bool>,
        /// Allow hanging punctuation (`<w:overflowPunct/>`)
        #[arg(long, action = clap::ArgAction::Set)]
        overflow_punct: Option<bool>,
        /// Enable/disable right-to-left paragraph direction (`<w:bidi/>`)
        #[arg(long, action = clap::ArgAction::Set)]
        bidi: Option<bool>,
        /// Suppress line numbering on matched paragraphs (`<w:suppressLineNumbers/>`)
        #[arg(long, action = clap::ArgAction::Set)]
        suppress_line_numbers: Option<bool>,
        /// Set or clear inline `<w:outlineLvl>` (`0`–`8`, `1`-`9`, or `none`)
        #[arg(long, alias = "outline-level")]
        outline_lvl: Option<String>,
        /// Remove explicit `<w:tabs>` elements from matched `<w:pPr>` blocks
        #[arg(long)]
        clear_tabs: bool,
        #[command(flatten)]
        track_args: TrackArgs,
        #[command(flatten)]
        commit: CommitArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Update paper size (a4|letter), orientation, margins, line numbering, and CJK docGrid
    Page {
        /// Path to `.docx` file
        file: PathBuf,
        /// Page paper size (`a4` or `letter`)
        #[arg(long)]
        paper: Option<String>,
        /// Page orientation (`portrait` or `landscape`)
        #[arg(long)]
        orientation: Option<String>,
        /// Uniform page margin for all four sides (e.g. `1in`, `2.54cm`, `72pt`, `1440tw`)
        #[arg(long)]
        margin: Option<String>,
        /// Top page margin (e.g. `1in`, `2.54cm`, `72pt`, `1440tw`)
        #[arg(long)]
        margin_top: Option<String>,
        /// Bottom page margin (e.g. `1in`, `2.54cm`, `72pt`, `1440tw`)
        #[arg(long)]
        margin_bottom: Option<String>,
        /// Left page margin (e.g. `1in`, `2.54cm`, `72pt`, `1440tw`)
        #[arg(long)]
        margin_left: Option<String>,
        /// Right page margin (e.g. `1in`, `2.54cm`, `72pt`, `1440tw`)
        #[arg(long)]
        margin_right: Option<String>,
        /// Binding gutter margin added to inside/left edge (e.g. `0.2in`, `0.5cm`, `14pt`, `284tw`)
        #[arg(long)]
        gutter: Option<String>,
        /// Margin line numbering mode (`continuous`, `page`, `section`, or `none`)
        #[arg(long)]
        line_numbers: Option<String>,
        /// Font family for the `LineNumber` style (e.g. `Times New Roman`)
        #[arg(long)]
        line_number_font: Option<String>,
        /// Font size for the `LineNumber` style (e.g. `9pt` or `小五`)
        #[arg(long)]
        line_number_size: Option<String>,
        /// Hex RGB color for the `LineNumber` style (e.g. `666666`)
        #[arg(long)]
        line_number_color: Option<String>,
        /// CJK document grid mode (`default`, `lines`, `lines-and-chars`, or `snap-to-chars`)
        #[arg(long)]
        doc_grid: Option<String>,
        /// Target lines per page for `<w:docGrid>`
        #[arg(long)]
        lines_per_page: Option<u32>,
        /// Target characters per line for `<w:docGrid>`
        #[arg(long)]
        chars_per_line: Option<u32>,
        /// Number of text columns (`<w:cols w:num="...">`)
        #[arg(long)]
        columns: Option<u32>,
        /// Space between columns (e.g. `0.5in`, `21pt`, `420tw`)
        #[arg(long)]
        col_space: Option<String>,
        /// Draw vertical separator lines between columns (`--col-sep` or `--col-sep=false`)
        #[arg(long, action = clap::ArgAction::Set, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        col_sep: Option<bool>,
        /// Enable/disable mirror margins for facing pages (`<w:mirrorMargins/>` in `word/settings.xml`: `true` or `false`)
        #[arg(long, action = clap::ArgAction::Set)]
        mirror_margins: Option<bool>,
        /// Enable/disable different odd & even page headers/footers (`<w:evenAndOddHeaders/>` in `word/settings.xml`: `true` or `false`)
        #[arg(long, action = clap::ArgAction::Set)]
        even_odd: Option<bool>,
        /// 0-based section index to update (updates all sections if omitted)
        #[arg(long)]
        section: Option<usize>,
        #[command(flatten)]
        track_args: TrackArgs,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Apply a built-in typography preset (nature-manuscript | nature-cover-letter | cn-thesis)
    Preset {
        /// Path to `.docx` file
        file: PathBuf,
        /// Built-in typography preset (`nature-manuscript`, `nature-cover-letter`, or `cn-thesis`)
        preset: String,
        #[command(flatten)]
        track_args: TrackArgs,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// List document sections (<w:sectPr>) with orientation, size, margins, and page numbering
    Sections {
        /// Path to `.docx` file
        file: PathBuf,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Insert a page break paragraph after target paragraph
    PageBreak {
        /// Path to `.docx` file
        file: PathBuf,
        /// Insert `<w:br w:type="page"/>` paragraph immediately after this paragraph selector or anchor
        #[arg(long)]
        after: String,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Insert a page, column, or typed section break (continuous|column|even|odd|page|next-page) after target paragraph
    Break {
        /// Path to `.docx` file
        file: PathBuf,
        /// Insert break immediately after this paragraph selector or anchor
        #[arg(long)]
        after: String,
        /// Break type (`continuous`, `column`, `even`, `odd`, `page`, or `next-page`)
        #[arg(long)]
        kind: String,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Wrap a paragraph range pA..pB inside its own Landscape section
    Landscape {
        /// Path to `.docx` file
        file: PathBuf,
        /// Inclusive paragraph range to wrap in a landscape section (`pA..pB` or `pA-pB`)
        #[arg(long)]
        range: String,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Configure page numbering format, restart value, and titlePg on a section
    PageNum {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based section index (default `0`)
        #[arg(long, default_value_t = 0)]
        section: usize,
        /// Page number format (`decimal`, `lowerRoman`, `upperRoman`, `lowerLetter`, or `upperLetter`)
        #[arg(long)]
        format: Option<String>,
        /// Restart page numbering at this integer (`w:start`)
        #[arg(long)]
        restart: Option<u32>,
        /// Enable/disable different first-page header/footer (`<w:titlePg/>`: `true` or `false`)
        #[arg(long, action = clap::ArgAction::Set)]
        title_pg: Option<bool>,
        /// Enable/disable different odd & even page headers/footers (`<w:evenAndOddHeaders/>` in `word/settings.xml`: `true` or `false`)
        #[arg(long, action = clap::ArgAction::Set)]
        even_odd: Option<bool>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// List paragraph, character, and table styles in the document
    ///
    /// List styles defined in `word/styles.xml`.
    Styles {
        /// Path to `.docx` file
        file: PathBuf,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Create/update a named style (supports CN/EN aliases) and optionally apply to --range
    StyleSet {
        /// Path to `.docx` file
        file: PathBuf,
        /// Style ID or CN/EN alias to create or update (e.g. `Heading1`, `Normal`, `正文`)
        #[arg(long)]
        style_id: String,
        /// Optional paragraph range (`p0..p10`) to apply the style to
        #[arg(long)]
        range: Option<String>,
        /// Latin/ASCII font family (e.g. `Times New Roman`)
        #[arg(long)]
        font: Option<String>,
        /// East Asia font family (e.g. `宋体`, `黑体`)
        #[arg(long)]
        east_asia: Option<String>,
        /// Font size in points (`12pt`, `10.5`) or Chinese sizes (`小四`, `五号`)
        #[arg(long)]
        size: Option<String>,
        /// Set bold (`true` or `false`)
        #[arg(long, action = clap::ArgAction::Set)]
        bold: Option<bool>,
        /// Set italic (`true` or `false`)
        #[arg(long, action = clap::ArgAction::Set)]
        italic: Option<bool>,
        /// Hex RGB text color (`RRGGBB`, `#RRGGBB`, or `auto`)
        #[arg(long)]
        color: Option<String>,
        /// Paragraph alignment (`left`, `center`, `right`, `justify`, or `distribute`)
        #[arg(long)]
        align: Option<String>,
        /// Synchronize font changes onto associated `word/numbering.xml` heading levels
        #[arg(long)]
        sync_numbering: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Import styles and optional theme from a reference `.docx`
    ///
    /// Import styles (plus transitive `basedOn`/`link`/`next` dependencies) and optional `word/theme/theme1.xml` from a reference `.docx` (companion to `wordx style import`).
    StyleImport(StyleImportArgs),
    /// Clear direct run formatting overrides across targeted paragraphs (keeps math/fields/superscript)
    Clear {
        /// Path to .docx file
        file: PathBuf,
        #[command(flatten)]
        scope: FormatScopeArgs,
        /// Include paragraphs inside tables when using `--all`
        #[arg(long)]
        include_tables: bool,
        /// Paragraph range (`p0..p10` or `p0-p10`)
        #[arg(long)]
        range: Option<String>,
        /// Target a single paragraph by substring anchor
        #[arg(long)]
        anchor: Option<String>,
        #[command(flatten)]
        commit: CommitArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Insert a TOC, Table of Figures (TOF), or List of Tables (LOT) field (quiet-open, pure-Rust cached population by default)
    Toc {
        /// Path to `.docx` file
        file: PathBuf,
        /// Field kind (`toc`, `tof` Table of Figures, or `lot` List of Tables)
        #[arg(long, default_value = "toc")]
        kind: String,
        /// Insert TOC/TOF/LOT block after this paragraph selector or anchor
        #[arg(long)]
        after: Option<String>,
        /// Heading text inserted above the TOC/TOF/LOT field
        #[arg(long)]
        title: Option<String>,
        /// Heading outline level range (e.g. `1-3`)
        #[arg(long)]
        levels: Option<String>,
        /// Caption SEQ label for `tof`/`lot` (e.g. `Figure` or `Table`)
        #[arg(long)]
        label: Option<String>,
        /// Pre-populate cached TOC entries in pure Rust (`--populate` or `--populate=false`)
        #[arg(long, action = clap::ArgAction::Set, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        populate: Option<bool>,
        /// Skip pure-Rust cached entry population (insert empty field result)
        #[arg(long)]
        no_populate: bool,
        /// Wrap the TOC field in a Word `<w:sdt>` gallery Content Control
        #[arg(long)]
        wrap_sdt: bool,
        /// Harden `TOC1`–`TOC3` / `TableofFigures` styles with Latin+CJK fonts and dot-leader tabs
        #[arg(long)]
        harden_styles: bool,
        /// Set `<w:updateFields w:val="true"/>` in `word/settings.xml`
        #[arg(long)]
        update_fields_on_open: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Harden TOC1-TOC3 & TableofFigures styles with Latin+CJK fonts and right-aligned dot-leader tab stops
    TocStyles {
        /// Path to `.docx` file
        file: PathBuf,
        /// Latin/ASCII font family for TOC styles (e.g. `Times New Roman`)
        #[arg(long)]
        latin_font: Option<String>,
        /// East Asia font family for TOC styles (e.g. `宋体`)
        #[arg(long)]
        cjk_font: Option<String>,
        /// TOC level range to harden (e.g. `1-3`)
        #[arg(long)]
        levels: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Harden Bibliography and Zotero Bibliography styles (Latin/CJK fonts, `snapToGrid=0`, hanging indent), clear stale paragraph-level `w:firstLine` / `w:firstLineChars`, and normalize `<w:pPr><w:rPr>`
    BibStyle {
        /// Path to `.docx` file
        file: PathBuf,
        /// Latin/ASCII font family for bibliography styles (e.g. `Times New Roman`)
        #[arg(long)]
        latin_font: Option<String>,
        /// East Asia font family for bibliography styles (e.g. `宋体`)
        #[arg(long)]
        cjk_font: Option<String>,
        /// Hanging indent as integer twips or length string (e.g. `420`, `21pt`, `2ch`)
        #[arg(long)]
        hanging_indent: Option<String>,
        /// Space before bibliography paragraphs in twips
        #[arg(long)]
        space_before_twips: Option<u32>,
        /// Space after bibliography paragraphs in twips
        #[arg(long)]
        space_after_twips: Option<u32>,
        /// Line spacing (`1.5`, `20pt`, `exact:20pt`, or `atleast:20pt`)
        #[arg(long)]
        line_spacing: Option<String>,
        /// Target bibliography font size (e.g. `7.5pt`, `六号`, `10.5pt`) synchronized onto styles and bibliography runs
        #[arg(long)]
        size: Option<String>,
        /// Insert <w:keepNext/> on numbered CJK bibliography entries followed by unnumbered parallel English entries
        #[arg(long)]
        keep_next_bilingual: bool,
        /// Create `ZoteroBibliography` style in `word/styles.xml` if absent
        #[arg(long)]
        create_zotero_bib: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Remove stray inline <w:outlineLvl> from non-heading paragraphs while preserving real headings
    CleanOutline {
        /// Path to `.docx` file
        file: PathBuf,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Normalize OMML equation fonts (default Cambria Math), <m:sty>, and Unicode U+2212 minus signs
    Math {
        /// Path to .docx file
        file: PathBuf,
        #[command(flatten)]
        scope: FormatScopeArgs,
        /// Include equations inside table cells when using `--all`
        #[arg(long)]
        include_tables: bool,
        /// Paragraph range (`p0..p10` or `p0-p10`)
        #[arg(long)]
        range: Option<String>,
        /// Target a single paragraph by substring anchor
        #[arg(long)]
        anchor: Option<String>,
        /// Target OMML math font family
        #[arg(long, default_value = "Cambria Math")]
        font: String,
        /// Replace ASCII `-` inside `<m:t>` with Unicode minus U+2212 (`−`); defaults to `false` unless `--fix-minus` (or `--only-minus`) is passed
        #[arg(long)]
        fix_minus: bool,
        /// Normalize `<m:sty>` style tags on math runs and split merged operator+identifier runs (default `true`)
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        normalize_sty: bool,
        /// With `--fix-minus` (or standalone), strictly convert ASCII `-` inside `<m:t>` to Unicode minus U+2212 (`−`) without mutating `<m:sty>` or math font tags
        #[arg(long)]
        only_minus: bool,
        /// Additional tokens to force upright (`<m:sty m:val="p"/>`), comma-separated (e.g. `--upright-tokens O,A,c`)
        #[arg(long, value_delimiter = ',')]
        upright_tokens: Vec<String>,
        #[command(flatten)]
        commit: CommitArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Inspect or upgrade Word `compatibilityMode` in `word/settings.xml` (e.g. `--upgrade 15` for Word 2013+/OMML)
    Compat {
        /// Path to .docx file
        file: PathBuf,
        /// Target compatibilityMode value (e.g. `15` for Word 2013+); omit to inspect current mode
        #[arg(long)]
        upgrade: Option<u32>,
        #[command(flatten)]
        commit: CommitArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Set, update, or clear a VML header watermark (PowerPlusWaterMarkObject1)
    Watermark {
        /// Path to `.docx` file
        file: PathBuf,
        /// Watermark text (required unless `--clear` is set)
        #[arg(long)]
        text: Option<String>,
        /// Watermark hex RGB fill color (e.g. `C0C0C0`)
        #[arg(long, default_value = "C0C0C0")]
        color: String,
        /// Rotation angle in degrees (default `-45`)
        #[arg(long, default_value_t = -45, allow_hyphen_values = true)]
        angle: i32,
        /// Watermark font family (default `Times New Roman`)
        #[arg(long, default_value = "Times New Roman")]
        font: String,
        /// Watermark font size in points (`0` for auto-fit; default `0`)
        #[arg(long, default_value_t = 0)]
        size: u16,
        /// Remove existing watermark shapes from section headers
        #[arg(long)]
        clear: bool,
        /// 0-based section index to target (all sections if omitted)
        #[arg(long)]
        section: Option<usize>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Set or clear <w:pgBorders> page borders on document sections
    PageBorder {
        /// Path to `.docx` file
        file: PathBuf,
        /// Page border line style (`single`, `double`, `thick`, `dotted`, `dashed`, or `triple`)
        #[arg(long, default_value = "single")]
        style: String,
        /// Border hex RGB color (`RRGGBB` e.g. `000000`)
        #[arg(long, default_value = "000000")]
        color: String,
        /// Border line width in eighth-points (`1..=96`, default `12` = 1.5pt)
        #[arg(long, default_value_t = 12)]
        sz: u32,
        /// Border offset spacing in points (`0..=31`, default `24`)
        #[arg(long, default_value_t = 24)]
        space: u32,
        /// Border reference edge (`page` or `text`)
        #[arg(long)]
        offset_from: Option<String>,
        /// Remove `<w:pgBorders>` from targeted sections
        #[arg(long)]
        clear: bool,
        /// 0-based section index to target (all sections if omitted)
        #[arg(long)]
        section: Option<usize>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Inspect word/fontTable.xml declarations, embedded font targets, and unembedded non-standard fonts (or clean unused entries)
    Fonts {
        /// Path to `.docx` file
        file: PathBuf,
        /// Remove unused <w:font> entries from word/fontTable.xml and orphaned font embeds from fontTable.xml.rels
        #[arg(long)]
        clean_unused: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ListCmd {
    /// List native numbering.xml bulleted/numbered/outline paragraphs
    Ls {
        /// Path to `.docx` file
        file: PathBuf,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Insert native Word numbering.xml list items (supports level:text items, --num-id continuation, and --restart)
    Add {
        /// Path to `.docx` file
        file: PathBuf,
        /// List style kind (`bullet`, `decimal`, or `outline`)
        #[arg(long, default_value = "bullet")]
        kind: String,
        /// Insert list items after this paragraph selector or anchor
        #[arg(long)]
        after: Option<String>,
        /// List item entries (repeatable, or delimited by `--delimiter`; prefix `level:text` for nested levels)
        #[arg(long = "items", alias = "item")]
        items: Vec<String>,
        /// Delimiter splitting `--items` strings (default `|`)
        #[arg(long, default_value = "|")]
        delimiter: String,
        /// Existing `<w:numId>` to continue numbering from
        #[arg(long)]
        num_id: Option<u64>,
        /// Restart numbering on a fresh `<w:num>` instance
        #[arg(long)]
        restart: bool,
        /// Starting number when creating or restarting a numbered list
        #[arg(long)]
        start: Option<u64>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Rebind a range of numbered paragraphs onto a fresh <w:num> with <w:startOverride>
    Restart {
        /// Path to `.docx` file
        file: PathBuf,
        /// Paragraph range (`p0..p10` or `p0-p10`) of numbered items to restart
        #[arg(long)]
        range: String,
        /// New starting number for `<w:startOverride>` (default `1`)
        #[arg(long, default_value_t = 1)]
        start: u64,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum HeaderFooterCmd {
    /// List per-section header/footer bindings, sharing status, titlePg, and evenAndOddHeaders
    List {
        /// Path to `.docx` file
        file: PathBuf,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Create or update a section header/footer (supports {{PAGE}}, {{NUMPAGES}}, {{STYLEREF:...}})
    Set {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based section index (default `0`)
        #[arg(long, default_value_t = 0)]
        section: usize,
        /// Header/footer slot (`default`, `first`, or `even`)
        #[arg(long, default_value = "default")]
        kind: String,
        /// Header/footer text (supports `{{PAGE}}`, `{{NUMPAGES}}`, `{{STYLEREF:...}}`)
        #[arg(long)]
        text: Option<String>,
        /// Paragraph alignment (`left`, `center`, `right`, `justify`, or `distribute`)
        #[arg(long)]
        align: Option<String>,
        /// Append a native Word `PAGE` field
        #[arg(long)]
        page_num: bool,
        /// Append a native Word `NUMPAGES` field
        #[arg(long)]
        num_pages: bool,
        /// Insert a `STYLEREF` field referencing this style name (e.g. `Heading 1`)
        #[arg(long)]
        style_ref: Option<String>,
        /// Enable/disable different first-page header/footer (`<w:titlePg/>`: `true` or `false`)
        #[arg(long)]
        title_pg: Option<bool>,
        /// Enable/disable different odd & even page headers/footers (`<w:evenAndOddHeaders/>` in `word/settings.xml`: `true` or `false`)
        #[arg(long, action = clap::ArgAction::Set)]
        even_odd: Option<bool>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Unlink a section header/footer from earlier sections by cloning into a fresh part
    Unlink {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based section index to unlink from previous sections (default `0`)
        #[arg(long, default_value_t = 0)]
        section: usize,
        /// Header/footer slot (`default`, `first`, or `even`)
        #[arg(long, default_value = "default")]
        kind: String,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum SdtCmd {
    /// List all Word Content Controls with index, tag, alias, and text preview
    ///
    /// List all `<w:sdt>` Content Controls with index, `<w:id>`, `<w:tag>`, `<w:alias>`, kind, lock status, and text preview.
    List {
        /// Path to `.docx` file
        file: PathBuf,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Inspect full text and metadata of a single Content Control
    ///
    /// Inspect full text and `<w:sdtPr>` metadata of a single `<w:sdt>` Content Control.
    Get {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based Content Control index from `wordx sdt list`
        #[arg(long)]
        idx: Option<usize>,
        /// Content Control ID value
        ///
        /// Matches the Content Control `<w:id>` attribute value.
        #[arg(long)]
        id: Option<String>,
        /// Content Control tag value
        ///
        /// Matches the Content Control `<w:tag>` value.
        #[arg(long)]
        tag: Option<String>,
        /// Content Control display title
        ///
        /// Matches the Content Control `<w:alias>` display title.
        #[arg(long)]
        alias: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Update text inside a Content Control while preserving its metadata
    ///
    /// Update text inside a `<w:sdt>` Content Control while preserving `<w:sdtPr>`, `dataBinding`, tag, and run formatting (`rPr`).
    Set {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based Content Control index from `wordx sdt list`
        #[arg(long)]
        idx: Option<usize>,
        /// Content Control ID value
        ///
        /// Matches the Content Control `<w:id>` attribute value.
        #[arg(long)]
        id: Option<String>,
        /// Content Control tag value
        ///
        /// Matches the Content Control `<w:tag>` value.
        #[arg(long)]
        tag: Option<String>,
        /// Content Control display title
        ///
        /// Matches the Content Control `<w:alias>` display title.
        #[arg(long)]
        alias: Option<String>,
        /// Replacement plain text for the Content Control
        #[arg(long)]
        text: String,
        /// Allow updating even if the Content Control is locked
        ///
        /// Overrides a Content Control `<w:lock>` attribute.
        #[arg(long)]
        force: bool,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum TextboxCmd {
    /// List textboxes with view sync status and text preview
    ///
    /// List textboxes (`<wps:txbx>` / `<v:textbox>`) with `<mc:Choice>`/`<mc:Fallback>` sync status and text preview.
    List {
        /// Path to `.docx` file
        file: PathBuf,
        /// Target document part (`body`, `header1`, `footer1`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Read paragraphs and full text of a single textbox
    Read {
        /// Path to `.docx` file
        file: PathBuf,
        /// Target document part (`body`, `header1`, `footer1`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        /// 0-based textbox index from `wordx textbox list`
        #[arg(long)]
        idx: Option<usize>,
        /// Drawing or shape ID
        ///
        /// Matches `<wp:docPr id="...">` or VML shape ID.
        #[arg(long)]
        id: Option<String>,
        /// Drawing or shape name
        ///
        /// Matches `<wp:docPr name="...">` or shape name.
        #[arg(long)]
        name: Option<String>,
        /// Match textbox whose text contains this substring
        #[arg(long)]
        anchor: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Replace text inside a textbox across modern and fallback views
    ///
    /// Replace text inside a textbox (`<wps:txbx>` / `<v:textbox>`) while keeping `<mc:Choice>` and `<mc:Fallback>` synchronized.
    ReplaceText {
        /// Path to `.docx` file
        file: PathBuf,
        /// Target document part (`body`, `header1`, `footer1`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        /// 0-based textbox index from `wordx textbox list`
        #[arg(long)]
        idx: Option<usize>,
        /// Drawing or shape ID
        ///
        /// Matches `<wp:docPr id="...">` or VML shape ID.
        #[arg(long)]
        id: Option<String>,
        /// Drawing or shape name
        ///
        /// Matches `<wp:docPr name="...">` or shape name.
        #[arg(long)]
        name: Option<String>,
        /// Match textbox whose text contains this substring
        #[arg(long)]
        anchor: Option<String>,
        /// Substring inside the textbox to replace (replaces full textbox text if omitted)
        #[arg(long)]
        old: Option<String>,
        /// Replacement text
        #[arg(long)]
        new: String,
        /// Replace all matching occurrences inside the textbox
        #[arg(long)]
        all: bool,
        /// Treat `--new` as literal plain text without inline Markdown parsing
        #[arg(long)]
        plain: bool,
        /// Emit Word Track Changes instead of silent edits
        ///
        /// Emits `<w:ins>` / `<w:del>` Track Changes instead of silent edits.
        #[arg(long)]
        track: bool,
        /// Author name recorded on Track Changes elements (defaults to configured wordx author)
        #[arg(long)]
        author: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum BookmarkCmd {
    /// List document bookmarks (excludes internal Word bookmarks unless `--all`)
    ///
    /// List bookmarks in `word/document.xml` (excludes internal `_GoBack` / `_Ref*` bookmarks unless `--all` is passed).
    List {
        /// Path to `.docx` file
        file: PathBuf,
        /// Include internal Word bookmarks (`_GoBack`, `_Ref*`, etc.)
        #[arg(long)]
        all: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Add a bookmark wrapping target text or a whole paragraph
    ///
    /// Add a `<w:bookmarkStart>` / `<w:bookmarkEnd>` pair wrapping target text or a whole paragraph.
    Add {
        /// Path to `.docx` file
        file: PathBuf,
        /// Target paragraph selector (`p3`, `id:<paraId>`, or `bm:<name>`)
        #[arg(long)]
        para: Option<String>,
        /// Target paragraph by unique substring
        #[arg(long)]
        anchor: Option<String>,
        /// Bookmark name
        ///
        /// Sets the bookmark `w:name` attribute.
        #[arg(long)]
        name: String,
        /// Exact substring within the paragraph to wrap (wraps entire paragraph if omitted)
        #[arg(long)]
        text: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Delete a bookmark by `--name` or `--id`
    Delete {
        /// Path to `.docx` file
        file: PathBuf,
        /// Bookmark name to remove
        ///
        /// Matches the bookmark `w:name` attribute.
        #[arg(long)]
        name: Option<String>,
        /// Bookmark numeric ID to remove
        ///
        /// Matches the bookmark numeric `w:id` attribute.
        #[arg(long)]
        id: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum TemplateCmd {
    /// Scan body, tables, headers, footers, and notes for {{key}} placeholders and syntax warnings
    Inspect {
        /// Path to `.docx` file
        file: PathBuf,
        /// Include `<w:sdt>` Content Controls when scanning placeholders
        #[arg(long)]
        include_sdt: bool,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Substitute {{key}} scalar and {{#array}}...{{/array}} table-row placeholders from a JSON file
    Fill {
        /// Path to `.docx` file
        file: PathBuf,
        /// Path to JSON data file supplying `{{key}}` and `{{#array}}` values
        #[arg(long)]
        data: PathBuf,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Fail if any placeholder in the document is missing from `--data`
        #[arg(long)]
        strict: bool,
        /// Parse inline Markdown/`$math$` inside substituted placeholder values
        #[arg(long)]
        rich: bool,
        /// Emit Word Track Changes (`<w:ins>` / `<w:del>`) instead of silent edits
        #[arg(long)]
        track: bool,
        /// Author name recorded on Track Changes elements (defaults to configured wordx author)
        #[arg(long)]
        author: Option<String>,
        /// Also substitute placeholders inside `<w:sdt>` Content Controls
        #[arg(long)]
        include_sdt: bool,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Args)]
struct CiteInjectArgs {
    /// Path to `.docx` file
    file: PathBuf,
    /// Target OOXML part: body (default), footnotes, or endnotes
    #[arg(long)]
    part: Option<String>,
    /// Target note w:id when `--part` is footnotes or endnotes
    #[arg(long)]
    note_id: Option<u64>,
    /// Target table index (0-based) for table cell injection
    #[arg(long)]
    table: Option<usize>,
    /// Target row index (0-based) for table cell injection
    #[arg(long)]
    row: Option<usize>,
    /// Target column index (0-based) for table cell injection
    #[arg(long)]
    col: Option<usize>,
    /// Target paragraph selector (`p3`, `id:<paraId>`, or `bm:<name>`)
    #[arg(long)]
    para: Option<String>,
    /// Target paragraph by unique substring
    #[arg(long)]
    anchor: Option<String>,
    /// Insert citation immediately after this substring inside the paragraph
    #[arg(long)]
    after: Option<String>,
    /// Zotero item key(s), Better BibTeX citekey(s), or BibTeX key(s) (comma-separated or repeated)
    #[arg(long, value_delimiter = ',')]
    keys: Vec<String>,
    /// Legacy alias for `--display` (or locator label when `--locator` is set)
    #[arg(long)]
    label: Option<String>,
    /// Initial visible citation display text (e.g. `[1]` or `(Smith, 2020)`)
    #[arg(long)]
    display: Option<String>,
    /// Locator value (e.g. `42`, `12-18`, or `Fig. 2`)
    #[arg(long)]
    locator: Option<String>,
    /// CSL locator label (`page`, `chapter`, `figure`, `section`, etc.)
    #[arg(long)]
    locator_label: Option<String>,
    /// Text prefix placed before the cited item inside the citation
    #[arg(long)]
    prefix: Option<String>,
    /// Text suffix placed after the cited item inside the citation
    #[arg(long)]
    suffix: Option<String>,
    /// Suppress author name in the formatted citation
    #[arg(long)]
    suppress_author: bool,
    /// JSON array of per-item `{ key, locator, label, prefix, suffix, suppress_author }` specs
    #[arg(long)]
    item_specs: Option<String>,
    /// Citation insertion mode (`live`, `placeholder`, or `endnote`)
    #[arg(long)]
    mode: Option<String>,
    /// Explicit path to Zotero SQLite database (`zotero.sqlite`)
    #[arg(long)]
    db: Option<PathBuf>,
    /// External `.bib` or `.ris` file to resolve `--keys` from
    #[arg(long)]
    bib: Option<PathBuf>,
    /// Resolve `--keys` via running Better BibTeX JSON-RPC
    #[arg(long)]
    bbt: bool,
    /// Custom Better BibTeX JSON-RPC URL
    #[arg(long)]
    bbt_url: Option<String>,
    /// Zotero library filter (`libraryID`, `groupID`, group name, or `user`/`personal`)
    #[arg(long, alias = "group")]
    library: Option<String>,
    /// CSL style slug or URI stored in `ZOTERO_PREF_*` if initializing preferences
    #[arg(long)]
    style: Option<String>,
    /// Format visible citation display run as superscript (`true` or `false`; default `true`)
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    superscript: bool,
    /// Write modified `.docx` to a separate output path instead of overwriting the input file
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Emit Word Track Changes (`<w:ins>` / `<w:del>`) instead of silent edits
    #[arg(long)]
    track: bool,
    /// Author name recorded on Track Changes elements (defaults to configured wordx author)
    #[arg(long)]
    author: Option<String>,
    /// Simulate edits and emit the report without writing any changes to disk
    #[arg(long)]
    dry_run: bool,
    /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
    #[arg(long)]
    word_sync: bool,
    /// Require the destination file's current SHA-256 hex digest to match before writing
    #[arg(long)]
    if_match: Option<String>,
    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct MetaSetArgs {
    /// Path to `.docx` file
    file: PathBuf,
    /// Document title (`dc:title` in `docProps/core.xml`)
    #[arg(long)]
    title: Option<String>,
    /// Primary author/creator (`dc:creator` in `docProps/core.xml`)
    #[arg(long)]
    creator: Option<String>,
    /// Document subject (`dc:subject` in `docProps/core.xml`)
    #[arg(long)]
    subject: Option<String>,
    /// Document description/abstract (`dc:description` in `docProps/core.xml`)
    #[arg(long)]
    description: Option<String>,
    /// Comma-separated keywords (`cp:keywords` in `docProps/core.xml`)
    #[arg(long)]
    keywords: Option<String>,
    /// Document category (`cp:category` in `docProps/core.xml`)
    #[arg(long)]
    category: Option<String>,
    /// Last modified by (`cp:lastModifiedBy` in `docProps/core.xml`)
    #[arg(long = "last-modified-by")]
    last_modified_by: Option<String>,
    /// Company/organization (`Company` in `docProps/app.xml`)
    #[arg(long)]
    company: Option<String>,
    /// Manager name (`Manager` in `docProps/app.xml`)
    #[arg(long)]
    manager: Option<String>,
    /// Custom property `KEY=VALUE` in `docProps/custom.xml` (repeatable; preserves `ZOTERO_PREF_*`)
    #[arg(long = "custom")]
    custom: Vec<String>,
    /// Write modified `.docx` to a separate output path instead of overwriting the input file
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Simulate edits and emit the report without writing any changes to disk
    #[arg(long)]
    dry_run: bool,
    /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
    #[arg(long)]
    word_sync: bool,
    /// Require the destination file's current SHA-256 hex digest to match before writing
    #[arg(long)]
    if_match: Option<String>,
    /// Emit machine-readable JSON output
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum MetaCmd {
    /// Read document properties and custom metadata
    ///
    /// Read `docProps/core.xml`, `docProps/app.xml`, and non-Zotero `docProps/custom.xml` properties.
    Get {
        /// Path to `.docx` file
        file: PathBuf,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Update document properties and custom metadata
    ///
    /// Update `docProps/core.xml`, `docProps/app.xml`, and non-Zotero `docProps/custom.xml` properties while preserving `ZOTERO_PREF_*`.
    Set(Box<MetaSetArgs>),
}

#[derive(Subcommand)]
enum ProtectCmd {
    /// Inspect current document editing protection (<w:documentProtection>) in word/settings.xml
    Get {
        /// Path to `.docx` file
        file: PathBuf,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Set or update document editing protection (<w:documentProtection>)
    Set {
        /// Path to `.docx` file
        file: PathBuf,
        /// Protection mode (`read-only`, `comments`, `tracked-changes`, `forms`)
        #[arg(long)]
        mode: String,
        /// Optional password to lock protection (OOXML SHA-512 agile hash; never echoed)
        #[arg(long)]
        password: Option<String>,
        /// Current protection password required when overwriting an existing password-protected document (never echoed)
        #[arg(long)]
        current_password: Option<String>,
        /// Also enforce formatting restrictions (`w:formatting="1"`)
        #[arg(long)]
        formatting: bool,
        /// Bypass current-password verification when overwriting an existing password-protected document
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        commit: CommitArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Clear document editing protection (<w:documentProtection>)
    Clear {
        /// Path to `.docx` file
        file: PathBuf,
        /// Password required to clear a password-protected document (never echoed)
        #[arg(long)]
        password: Option<String>,
        /// Bypass password verification and forcibly remove <w:documentProtection>
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        commit: CommitArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum StyleCmd {
    /// Import styles and optional theme from a reference `.docx`
    ///
    /// Import styles (plus transitive `basedOn`/`link`/`next` dependencies) and optional `word/theme/theme1.xml` from a reference `.docx`.
    Import(StyleImportArgs),
}

#[derive(Subcommand)]
enum ChartCmd {
    /// List native DrawingML charts in a .docx package
    List {
        /// Path to `.docx` file
        file: PathBuf,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Inspect chart type, title, axes, series data, formulas, and embedded .xlsx link
    Inspect {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based chart index or part path (e.g. `0` or `word/charts/chart1.xml`)
        #[arg(long, default_value = "0")]
        index: String,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Surgically update chart title, series name, cached categories/values, and embedded .xlsx cells
    UpdateData {
        /// Path to `.docx` file
        file: PathBuf,
        /// 0-based chart index or part path (e.g. `0` or `word/charts/chart1.xml`)
        #[arg(long, default_value = "0")]
        index: String,
        /// New chart title text
        #[arg(long)]
        title: Option<String>,
        /// 0-based series index to update (defaults to `0` when updating series fields)
        #[arg(long)]
        series: Option<usize>,
        /// New display name for the targeted series
        #[arg(long)]
        series_name: Option<String>,
        /// Comma-separated numeric values for the series (updates XML cache and linked `.xlsx`)
        #[arg(long)]
        values: Option<String>,
        /// Comma-separated category labels (updates XML cache and linked `.xlsx`)
        #[arg(long)]
        categories: Option<String>,
        /// Write modified `.docx` to a separate output path instead of overwriting the input file
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Simulate edits and emit the report without writing any changes to disk
        #[arg(long)]
        dry_run: bool,
        /// Synchronize a live Microsoft Word window (save/close before atomic write, reopen after)
        #[arg(long)]
        word_sync: bool,
        /// Require the destination file's current SHA-256 hex digest to match before writing
        #[arg(long)]
        if_match: Option<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
}

static CLI_DIFF_PREVIEW: AtomicBool = AtomicBool::new(false);
static CLI_NO_BACKUP: AtomicBool = AtomicBool::new(false);

fn make_commit(
    dry_run: bool,
    word_sync: bool,
    cfg: &WordxConfig,
    if_match: Option<String>,
) -> CommitOptions {
    CommitOptions {
        dry_run,
        word_sync,
        session_backup: !CLI_NO_BACKUP.load(Ordering::Relaxed) && cfg.session_backup,
        expected_sha256: if_match,
        diff: CLI_DIFF_PREVIEW.load(Ordering::Relaxed),
    }
}

fn make_commit_args(args: &CommitArgs, cfg: &WordxConfig) -> CommitOptions {
    make_commit(args.dry_run, args.word_sync, cfg, args.if_match.clone())
}

pub(crate) fn render_completions(shell: Shell) -> Vec<u8> {
    let builder = std::thread::Builder::new().stack_size(8 * 1024 * 1024);
    if let Ok(handle) = builder.spawn(move || {
        let mut cmd = Cli::command();
        let mut buf = Vec::new();
        generate(shell, &mut cmd, "wordx", &mut buf);
        buf
    }) && let Ok(buf) = handle.join()
    {
        return buf;
    }
    let mut cmd = Cli::command();
    let mut buf = Vec::new();
    generate(shell, &mut cmd, "wordx", &mut buf);
    buf
}

#[cfg(target_os = "windows")]
fn main() -> ExitCode {
    output::install_broken_pipe_panic_hook();
    match std::thread::Builder::new()
        .name("wordx-main".to_string())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| output::run_with_broken_pipe_guard_code(run_main))
    {
        Ok(handle) => match handle.join() {
            Ok(code) => ExitCode::from(code),
            Err(payload) => {
                if output::is_broken_pipe_panic_payload(payload.as_ref()) {
                    ExitCode::from(EXIT_OK)
                } else {
                    ExitCode::from(output::EXIT_PANIC)
                }
            }
        },
        Err(_) => output::run_with_broken_pipe_guard(run_main),
    }
}

#[cfg(not(target_os = "windows"))]
fn main() -> ExitCode {
    output::install_broken_pipe_panic_hook();
    output::run_with_broken_pipe_guard(run_main)
}

fn run_main() -> u8 {
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let matches = match help::command_for_args(Cli::command(), raw_args.iter().skip(1))
        .try_get_matches_from(&raw_args)
    {
        Ok(matches) => matches,
        Err(err) => {
            let code = if err.use_stderr() {
                EXIT_USAGE_ERROR
            } else {
                EXIT_OK
            };
            let _ = err.print();
            return code;
        }
    };
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(err) => {
            let code = if err.use_stderr() {
                EXIT_USAGE_ERROR
            } else {
                EXIT_OK
            };
            let _ = err.print();
            return code;
        }
    };
    CLI_DIFF_PREVIEW.store(cli.diff, Ordering::Relaxed);
    CLI_NO_BACKUP.store(cli.no_backup, Ordering::Relaxed);
    let cfg = if cli.ignore_config || matches!(cli.command, Commands::Doctor { .. }) {
        WordxConfig::default()
    } else {
        match WordxConfig::load() {
            Ok(cfg) => cfg,
            Err(err) => {
                use std::io::Write;
                let msg = err.to_string();
                let _ = writeln!(
                    std::io::stderr(),
                    "error: {}",
                    output::escape_terminal_multiline(&msg)
                );
                return EXIT_RUNTIME_ERROR;
            }
        }
    };

    let result = match cli.command {
        Commands::New {
            file,
            preset,
            from_dotx,
            from_md,
            resource_dir,
            clear_body,
            title,
            author,
            paper,
            force,
            json,
        } => cmd_new_full(
            &file,
            &preset,
            from_dotx.as_deref(),
            from_md.as_deref(),
            resource_dir.as_deref(),
            clear_body,
            &paper,
            title.as_deref(),
            author.as_deref(),
            force,
            json,
        ),
        Commands::Inspect { file, fast, json } => cmd_inspect(&file, fast, json),
        Commands::Outline { file, part, json } => cmd_outline(&file, part.as_deref(), json),
        Commands::Stats {
            file,
            view,
            by_section,
            exclude_tables,
            include_footnotes,
            section,
            body_only,
            exclude_refs,
            exclude_captions,
            exclude_sections,
            sync_app_xml,
            output,
            dry_run,
            word_sync,
            if_match,
            json,
        } => wordx_review::StatsView::parse(&view)
            .map_err(|e| e.to_string())
            .and_then(|parsed_view| {
                let filter = StatsFilterOptions {
                    body_only,
                    exclude_refs,
                    exclude_captions,
                    exclude_sections,
                    section: section.clone(),
                    view: parsed_view,
                };
                cmd_stats_with_opts(
                    &file,
                    output.as_deref(),
                    parsed_view,
                    by_section,
                    exclude_tables,
                    include_footnotes,
                    section.as_deref(),
                    &filter,
                    sync_app_xml,
                    make_commit(dry_run, word_sync, &cfg, if_match),
                    json,
                )
            }),
        Commands::Read {
            file,
            scope,
            range,
            part,
            format,
            view,
            inline_tables,
            include_notes,
            include_comments,
            limit,
            offset,
            max_chars,
        } => cmd_read_with_scope(
            &file,
            &ReadSliceOptions {
                para: None,
                range: range.as_deref(),
                section: None,
                inline_tables,
                include_notes,
                include_comments,
            },
            &scope.to_scope_query(),
            part.as_deref(),
            format,
            view,
            limit,
            offset,
            max_chars,
        ),
        Commands::Search {
            file,
            pattern,
            part,
            scope,
            regex,
            view,
            json,
            limit,
            offset,
            max_chars,
        } => cmd_search_with_scope(
            &file,
            &pattern,
            part.as_deref(),
            &scope.to_scope_query(),
            regex,
            view,
            json,
            limit,
            offset,
            max_chars,
        ),
        Commands::Validate { file, strict, json } => cmd_validate_with_opts(&file, strict, json),
        Commands::Lint {
            file,
            profile,
            fail_on,
            range,
            scope,
            include_doc_issues,
            json,
        } => {
            let prof = profile.map(Into::into).unwrap_or(cfg.default_profile);
            cmd_lint_with_scope(
                &file,
                prof,
                fail_on,
                range.as_deref(),
                &scope.to_scope_query(),
                include_doc_issues,
                json,
            )
        }
        Commands::CheckDir {
            target,
            profile,
            fail_on,
            recursive,
            strict,
            json,
        } => {
            let prof = profile.map(Into::into).unwrap_or(cfg.default_profile);
            cmd_check_dir(&target, prof, fail_on, recursive, strict, json)
        }
        Commands::Edit { action } => match action {
            EditCmd::ReplaceText {
                file,
                part,
                para,
                anchor,
                old,
                new,
                output,
                all,
                plain,
                track,
                word_diff,
                include_sdt,
                preserve_vert_align,
                author,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_edit_replace_with_opts(
                &file,
                output.as_deref(),
                part.as_deref(),
                para.as_deref(),
                anchor.as_deref(),
                &old,
                &new,
                all,
                plain,
                track,
                word_diff,
                include_sdt,
                preserve_vert_align,
                author.as_deref().unwrap_or(&cfg.author),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            EditCmd::InsertAfter { args } => args.execute(false, &cfg),
            EditCmd::InsertBefore { args } => args.execute(true, &cfg),
            EditCmd::DeletePara {
                file,
                para,
                anchor,
                output,
                track,
                author,
                allow_citation_delete,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_edit_delete(
                &file,
                output.as_deref(),
                para.as_deref(),
                anchor.as_deref(),
                track,
                author.as_deref().unwrap_or(&cfg.author),
                allow_citation_delete,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            EditCmd::AppendMd {
                file,
                md,
                md_file,
                resource_dir,
                after,
                output,
                track,
                author,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_edit_append_md(
                &file,
                output.as_deref(),
                md.as_deref(),
                md_file.as_deref(),
                resource_dir.as_deref(),
                after.as_deref(),
                track,
                author.as_deref().unwrap_or(&cfg.author),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            EditCmd::SplitPara {
                file,
                part,
                para,
                anchor,
                after,
                before,
                at_char,
                occurrence,
                preserve_heading_props,
                track_args,
                commit,
                json,
            } => {
                let is_before = before.is_some();
                let split_anchor = before.or(after);
                cmd_edit_split_para(
                    &file,
                    commit.output.as_deref(),
                    part.as_deref(),
                    para.as_deref(),
                    anchor.as_deref(),
                    split_anchor.as_deref(),
                    occurrence,
                    is_before,
                    at_char,
                    track_args.track,
                    track_args.author.as_deref().unwrap_or(&cfg.author),
                    preserve_heading_props,
                    make_commit_args(&commit, &cfg),
                    json,
                )
            }
        },
        Commands::Format { action } => match action {
            FormatCmd::Inspect {
                file,
                range,
                scope,
                json,
            } => cmd_format_inspect_with_scope(
                &file,
                range.as_deref(),
                &scope.to_scope_query(),
                json,
            ),
            FormatCmd::Text {
                file,
                scope,
                include_tables,
                range,
                anchor,
                font,
                east_asia,
                size,
                color,
                bold,
                italic,
                caps,
                underline,
                highlight,
                clear_char_spacing,
                sync_numbering,
                replace_font,
                track_args,
                commit,
                json,
            } => {
                let track_opts = track_args.to_format_track(&cfg.author);
                cmd_format_text_with_scope_and_track(
                    &file,
                    commit.output.as_deref(),
                    scope.all,
                    include_tables,
                    range.as_deref(),
                    anchor.as_deref(),
                    &scope.to_scope_query(),
                    font.as_deref(),
                    east_asia.as_deref(),
                    size.as_deref(),
                    color.as_deref(),
                    bold,
                    italic,
                    caps.as_deref(),
                    underline.as_deref(),
                    highlight.as_deref(),
                    clear_char_spacing,
                    sync_numbering,
                    replace_font.as_deref(),
                    track_opts.as_ref(),
                    make_commit_args(&commit, &cfg),
                    json,
                )
            }
            FormatCmd::Para {
                file,
                scope,
                include_tables,
                range,
                anchor,
                align,
                line_spacing,
                space_before,
                space_after,
                first_line,
                hanging,
                left_indent,
                right_indent,
                set_style,
                keep_next,
                keep_lines,
                page_break_before,
                widow_control,
                auto_space_cjk,
                kinsoku,
                overflow_punct,
                bidi,
                suppress_line_numbers,
                outline_lvl,
                clear_tabs,
                track_args,
                commit,
                json,
            } => {
                let track_opts = track_args.to_format_track(&cfg.author);
                cmd_format_para_with_scope_and_track(
                    &file,
                    commit.output.as_deref(),
                    scope.all,
                    include_tables,
                    range.as_deref(),
                    anchor.as_deref(),
                    &scope.to_scope_query(),
                    align.as_deref(),
                    line_spacing.as_deref(),
                    space_before.as_deref(),
                    space_after.as_deref(),
                    first_line.as_deref(),
                    hanging.as_deref(),
                    left_indent.as_deref(),
                    right_indent.as_deref(),
                    set_style.as_deref(),
                    keep_next,
                    keep_lines,
                    page_break_before,
                    widow_control,
                    auto_space_cjk,
                    kinsoku,
                    overflow_punct,
                    bidi,
                    suppress_line_numbers,
                    outline_lvl.as_deref(),
                    clear_tabs,
                    track_opts.as_ref(),
                    make_commit_args(&commit, &cfg),
                    json,
                )
            }
            FormatCmd::Page {
                file,
                paper,
                orientation,
                margin,
                margin_top,
                margin_bottom,
                margin_left,
                margin_right,
                gutter,
                line_numbers,
                line_number_font,
                line_number_size,
                line_number_color,
                doc_grid,
                lines_per_page,
                chars_per_line,
                columns,
                col_space,
                col_sep,
                mirror_margins,
                even_odd,
                section,
                track_args,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => {
                let track_opts = track_args.to_format_track(&cfg.author);
                cmd_format_page_with_track(
                    &file,
                    output.as_deref(),
                    paper.as_deref(),
                    orientation.as_deref(),
                    margin.as_deref(),
                    margin_top.as_deref(),
                    margin_bottom.as_deref(),
                    margin_left.as_deref(),
                    margin_right.as_deref(),
                    gutter.as_deref(),
                    line_numbers.as_deref(),
                    line_number_font.as_deref(),
                    line_number_size.as_deref(),
                    line_number_color.as_deref(),
                    doc_grid.as_deref(),
                    lines_per_page,
                    chars_per_line,
                    columns,
                    col_space.as_deref(),
                    col_sep,
                    mirror_margins,
                    even_odd,
                    section,
                    track_opts.as_ref(),
                    make_commit(dry_run, word_sync, &cfg, if_match),
                    json,
                )
            }
            FormatCmd::Preset {
                file,
                preset,
                track_args,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => {
                let track_opts = track_args.to_format_track(&cfg.author);
                cmd_format_preset_with_track(
                    &file,
                    output.as_deref(),
                    &preset,
                    track_opts.as_ref(),
                    make_commit(dry_run, word_sync, &cfg, if_match),
                    json,
                )
            }
            FormatCmd::Sections { file, json } => cmd_format_sections(&file, json),
            FormatCmd::PageBreak {
                file,
                after,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_format_page_break(
                &file,
                output.as_deref(),
                &after,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FormatCmd::Break {
                file,
                after,
                kind,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_format_break(
                &file,
                output.as_deref(),
                &after,
                &kind,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FormatCmd::Landscape {
                file,
                range,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_format_landscape(
                &file,
                output.as_deref(),
                &range,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FormatCmd::PageNum {
                file,
                section,
                format,
                restart,
                title_pg,
                even_odd,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_format_page_num(
                &file,
                output.as_deref(),
                section,
                format.as_deref(),
                restart,
                title_pg,
                even_odd,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FormatCmd::Styles { file, json } => cmd_format_styles(&file, json),
            FormatCmd::StyleSet {
                file,
                style_id,
                range,
                font,
                east_asia,
                size,
                bold,
                italic,
                color,
                align,
                sync_numbering,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_format_style_set_with_opts(
                &file,
                output.as_deref(),
                &style_id,
                range.as_deref(),
                font.as_deref(),
                east_asia.as_deref(),
                size.as_deref(),
                bold,
                italic,
                color.as_deref(),
                align.as_deref(),
                sync_numbering,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FormatCmd::StyleImport(args) => args.execute(&cfg),
            FormatCmd::Clear {
                file,
                scope,
                include_tables,
                range,
                anchor,
                commit,
                json,
            } => cmd_format_clear_with_scope(
                &file,
                commit.output.as_deref(),
                scope.all,
                include_tables,
                range.as_deref(),
                anchor.as_deref(),
                &scope.to_scope_query(),
                make_commit_args(&commit, &cfg),
                json,
            ),
            FormatCmd::Toc {
                file,
                kind,
                after,
                title,
                levels,
                label,
                populate,
                no_populate,
                wrap_sdt,
                harden_styles,
                update_fields_on_open,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_format_toc_with_opts(
                &file,
                output.as_deref(),
                &kind,
                after.as_deref(),
                title.as_deref(),
                &FormatTocOptions {
                    levels,
                    label,
                    populate: if no_populate {
                        false
                    } else {
                        populate.unwrap_or(true)
                    },
                    wrap_sdt,
                    harden_styles,
                    update_fields_on_open,
                },
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FormatCmd::TocStyles {
                file,
                latin_font,
                cjk_font,
                levels,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_format_toc_styles(
                &file,
                output.as_deref(),
                latin_font.as_deref(),
                cjk_font.as_deref(),
                levels.as_deref(),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FormatCmd::BibStyle {
                file,
                latin_font,
                cjk_font,
                hanging_indent,
                space_before_twips,
                space_after_twips,
                line_spacing,
                size,
                keep_next_bilingual,
                create_zotero_bib,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_format_bib_style(
                &file,
                output.as_deref(),
                &FormatBibStyleOptions {
                    latin_font,
                    cjk_font,
                    hanging_indent,
                    space_before_twips,
                    space_after_twips,
                    line_spacing,
                    size,
                    keep_next_bilingual,
                    create_if_missing: None,
                    create_zotero_bibliography: create_zotero_bib,
                    dry_run,
                },
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FormatCmd::CleanOutline {
                file,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_format_clean_outline(
                &file,
                output.as_deref(),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FormatCmd::Math {
                file,
                scope,
                include_tables,
                range,
                anchor,
                font,
                fix_minus,
                normalize_sty,
                only_minus,
                upright_tokens,
                commit,
                json,
            } => cmd_format_math_with_scope(
                &file,
                commit.output.as_deref(),
                scope.all,
                include_tables,
                range.as_deref(),
                anchor.as_deref(),
                &scope.to_scope_query(),
                &font,
                fix_minus,
                normalize_sty,
                only_minus,
                &upright_tokens,
                make_commit_args(&commit, &cfg),
                json,
            ),
            FormatCmd::Compat {
                file,
                upgrade,
                commit,
                json,
            } => cmd_format_compat(
                &file,
                commit.output.as_deref(),
                upgrade,
                make_commit_args(&commit, &cfg),
                json,
            ),
            FormatCmd::Watermark {
                file,
                text,
                color,
                angle,
                font,
                size,
                clear,
                section,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_format_watermark(
                &file,
                output.as_deref(),
                text.as_deref(),
                &color,
                angle,
                &font,
                size,
                clear,
                section,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FormatCmd::PageBorder {
                file,
                style,
                color,
                sz,
                space,
                offset_from,
                clear,
                section,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_format_page_border(
                &file,
                output.as_deref(),
                &style,
                &color,
                sz,
                space,
                offset_from.as_deref(),
                clear,
                section,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FormatCmd::Fonts {
                file,
                clean_unused,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => {
                if clean_unused {
                    cmd_format_fonts_clean(
                        &file,
                        output.as_deref(),
                        make_commit(dry_run, word_sync, &cfg, if_match),
                        json,
                    )
                } else {
                    cmd_format_fonts(&file, json)
                }
            }
        },
        Commands::Table { action } => match action {
            TableCmd::List { file, json } => cmd_table_list(&file, json),
            TableCmd::Read {
                file,
                table,
                format,
            } => cmd_table_read(&file, table, format),
            TableCmd::SetCell {
                file,
                table,
                row,
                col,
                text,
                output,
                markup,
                track,
                author,
                dry_run,
                word_sync,
                if_match,
            } => cmd_table_set_cell(
                &file,
                output.as_deref(),
                table,
                row,
                col,
                &text,
                markup,
                track,
                author.as_deref().unwrap_or(&cfg.author),
                make_commit(dry_run, word_sync, &cfg, if_match),
            ),
            TableCmd::AppendRow {
                file,
                table,
                cells,
                delimiter,
                output,
                markup,
                track,
                author,
                dry_run,
                word_sync,
                if_match,
            } => cmd_table_append_row(
                &file,
                output.as_deref(),
                table,
                &cells,
                &delimiter,
                markup,
                track,
                author.as_deref().unwrap_or(&cfg.author),
                make_commit(dry_run, word_sync, &cfg, if_match),
            ),
            TableCmd::Checkbox {
                file,
                label,
                checked,
                output,
                track,
                author,
                dry_run,
                word_sync,
                if_match,
            } => cmd_table_checkbox(
                &file,
                output.as_deref(),
                &label,
                checked,
                track,
                author.as_deref().unwrap_or(&cfg.author),
                make_commit(dry_run, word_sync, &cfg, if_match),
            ),
            TableCmd::Sync { args } => cmd_table_sync(
                &args.file,
                &args.to_cmd_opts(&cfg),
                make_commit_args(&args.commit, &cfg),
            ),
            TableCmd::Reorder { args } => cmd_table_reorder(
                &args.sync.file,
                &args.to_cmd_opts(&cfg),
                make_commit_args(&args.sync.commit, &cfg),
            ),
            TableCmd::Link { args } => cmd_table_link(
                &args.file,
                &args.to_cmd_opts(),
                make_commit_args(&args.commit, &cfg),
            ),
            TableCmd::Style {
                file,
                table,
                preset,
                no_repeat_header,
                allow_row_split,
                track_args,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => {
                let track_opts = track_args.to_format_track(&cfg.author);
                cmd_table_style_with_track(
                    &file,
                    output.as_deref(),
                    table,
                    &preset,
                    !no_repeat_header,
                    !allow_row_split,
                    track_opts.as_ref(),
                    make_commit(dry_run, word_sync, &cfg, if_match),
                    json,
                )
            }
            TableCmd::InsertRow {
                file,
                table,
                before_row,
                cells,
                delimiter,
                output,
                markup,
                track,
                author,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_table_insert_row(
                &file,
                output.as_deref(),
                table,
                before_row,
                &cells,
                &delimiter,
                markup,
                track,
                author.as_deref().unwrap_or(&cfg.author),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            TableCmd::DeleteRow {
                file,
                table,
                row,
                allow_citation_delete,
                track,
                author,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_table_delete_row_tracked(
                &file,
                output.as_deref(),
                table,
                row,
                allow_citation_delete,
                track,
                author.as_deref().unwrap_or(&cfg.author),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            TableCmd::Merge {
                file,
                table,
                r1,
                c1,
                r2,
                c2,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_table_merge(
                &file,
                output.as_deref(),
                table,
                r1,
                c1,
                r2,
                c2,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            TableCmd::Split {
                file,
                table,
                row,
                col,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_table_split(
                &file,
                output.as_deref(),
                table,
                row,
                col,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            TableCmd::Widths {
                file,
                table,
                widths,
                percent,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_table_widths(
                &file,
                output.as_deref(),
                table,
                &widths,
                percent,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            TableCmd::Props {
                file,
                table,
                rows,
                cols,
                tbl_header,
                cant_split,
                shading,
                v_align,
                h_align,
                preset,
                margin,
                margin_top,
                margin_bottom,
                margin_left,
                margin_right,
                fit_text,
                track_args,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => {
                let track_opts = track_args.to_format_track(&cfg.author);
                cmd_table_props_with_track(
                    &file,
                    output.as_deref(),
                    table,
                    rows.as_deref(),
                    cols.as_deref(),
                    tbl_header,
                    cant_split,
                    shading.as_deref(),
                    v_align.as_deref(),
                    h_align.as_deref(),
                    preset.as_deref(),
                    margin,
                    margin_top,
                    margin_bottom,
                    margin_left,
                    margin_right,
                    fit_text,
                    track_opts.as_ref(),
                    make_commit(dry_run, word_sync, &cfg, if_match),
                    json,
                )
            }
            TableCmd::SetFormula {
                file,
                table,
                row,
                col,
                expr,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_table_set_formula(
                &file,
                output.as_deref(),
                table,
                row,
                col,
                &expr,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            TableCmd::Export {
                file,
                table,
                format,
                output,
                json,
            } => cmd_table_export(&file, output.as_deref(), table, format.as_deref(), json),
            TableCmd::FromCsv {
                file,
                csv,
                after,
                preset,
                has_header,
                delimiter,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_table_from_csv(
                &file,
                output.as_deref(),
                &csv,
                after.as_deref(),
                preset.as_deref(),
                has_header,
                delimiter.as_deref(),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            TableCmd::ConvertToText {
                file,
                table,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_table_convert_to_text(
                &file,
                output.as_deref(),
                table,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
        },
        Commands::Batch {
            file,
            script,
            output,
            track,
            author,
            dry_run,
            word_sync,
            if_match,
            json,
        } => cmd_batch(
            &file,
            output.as_deref(),
            &script,
            if track { Some(true) } else { None },
            author.as_deref().unwrap_or(&cfg.author),
            cfg.zotero_db_path.as_deref(),
            make_commit(dry_run, word_sync, &cfg, if_match),
            json,
        ),
        Commands::Review { action } => match action {
            ReviewCmd::Stats { file, json } => cmd_review_stats(&file, json),
            ReviewCmd::List {
                file,
                part,
                scope,
                json,
            } => cmd_review_list_with_scope(&file, part.as_deref(), &scope.to_scope_query(), json),
            ReviewCmd::Accept {
                file,
                ids,
                author,
                part,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => {
                let commit = make_commit(dry_run, word_sync, &cfg, if_match);
                match part.as_deref() {
                    Some(p) => cmd_review_accept_with_part(
                        &file,
                        output.as_deref(),
                        ids,
                        author,
                        Some(p),
                        commit,
                        json,
                    ),
                    None => cmd_review_accept(&file, output.as_deref(), ids, author, commit, json),
                }
            }
            ReviewCmd::Reject {
                file,
                ids,
                author,
                all,
                part,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => {
                let commit = make_commit(dry_run, word_sync, &cfg, if_match);
                match part.as_deref() {
                    Some(p) => cmd_review_reject_with_part(
                        &file,
                        output.as_deref(),
                        ids,
                        author,
                        all,
                        Some(p),
                        commit,
                        json,
                    ),
                    None => {
                        cmd_review_reject(&file, output.as_deref(), ids, author, all, commit, json)
                    }
                }
            }
            ReviewCmd::AcceptAll {
                file,
                output,
                strip_comments,
                part,
                dry_run,
                word_sync,
                if_match,
                json,
            } => {
                let commit = make_commit(dry_run, word_sync, &cfg, if_match);
                match part.as_deref() {
                    Some(p) => cmd_review_accept_all_with_part(
                        &file,
                        output.as_deref(),
                        strip_comments,
                        Some(p),
                        commit,
                        json,
                    ),
                    None => cmd_review_accept_all(
                        &file,
                        output.as_deref(),
                        strip_comments,
                        commit,
                        json,
                    ),
                }
            }
            ReviewCmd::RejectAll {
                file,
                output,
                part,
                dry_run,
                word_sync,
                if_match,
                json,
            } => {
                let commit = make_commit(dry_run, word_sync, &cfg, if_match);
                match part.as_deref() {
                    Some(p) => cmd_review_reject_with_part(
                        &file,
                        output.as_deref(),
                        Vec::new(),
                        None,
                        true,
                        Some(p),
                        commit,
                        json,
                    ),
                    None => cmd_review_reject_all(&file, output.as_deref(), commit, json),
                }
            }
            ReviewCmd::Summary {
                file,
                author,
                format,
                part,
                json,
            } => match part.as_deref() {
                Some(p) => cmd_review_summary_with_part(
                    &file,
                    author.as_deref(),
                    format.as_deref(),
                    Some(p),
                    json,
                ),
                None => cmd_review_summary(&file, author.as_deref(), format.as_deref(), json),
            },
            ReviewCmd::MergeFeedback {
                base,
                into,
                from,
                output,
                comments_only,
                dry_run,
                if_match,
                json,
            } => cmd_review_merge_feedback(
                &base,
                &into,
                &from,
                &output,
                comments_only,
                make_commit(dry_run, false, &cfg, if_match),
                json,
            ),
            ReviewCmd::ExportClean {
                file,
                output,
                strip_hidden,
                strip_comments,
                normalize_review_colors,
                dry_run,
                if_match,
                json,
            } => cmd_review_export_clean(
                &file,
                &output,
                strip_hidden,
                strip_comments,
                normalize_review_colors,
                make_commit(dry_run, false, &cfg, if_match),
                json,
            ),
        },
        Commands::Comments { action } => match action {
            CommentsCmd::List {
                file,
                unresolved_only,
                json,
            } => cmd_comments_list(&file, unresolved_only, json),
            CommentsCmd::Add {
                file,
                para,
                end_para,
                anchor,
                target_text,
                text,
                author,
                initials,
                reply_to,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_comments_add(
                &file,
                output.as_deref(),
                para.as_deref(),
                end_para.as_deref(),
                anchor.as_deref(),
                target_text.as_deref(),
                &text,
                author.as_deref().unwrap_or(&cfg.author),
                initials.as_deref(),
                reply_to.as_deref(),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            CommentsCmd::Resolve {
                file,
                id,
                reopen,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_comments_resolve(
                &file,
                output.as_deref(),
                &id,
                reopen,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            CommentsCmd::Delete {
                file,
                id,
                cascade,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_comments_delete(
                &file,
                output.as_deref(),
                &id,
                cascade,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            CommentsCmd::Strip {
                file,
                output,
                dry_run,
                word_sync,
                if_match,
            } => cmd_comments_strip(
                &file,
                output.as_deref(),
                make_commit(dry_run, word_sync, &cfg, if_match),
            ),
            CommentsCmd::Export {
                file,
                format,
                include_resolved,
                author,
                output,
                json,
            } => cmd_comments_export(
                &file,
                format.as_deref(),
                include_resolved,
                author.as_deref(),
                output.as_deref(),
                json,
            ),
        },
        Commands::Cite { action } => match action {
            CiteCmd::List {
                file,
                db,
                bib,
                library,
                list_libraries,
                collection,
                recursive,
                tags,
                item_types,
                limit,
                json,
            } => {
                if list_libraries {
                    cmd_cite_list_libraries(db.as_deref(), cfg.zotero_db_path.as_deref(), json)
                } else {
                    let has_lib_filters = db.is_some()
                        || bib.is_some()
                        || library.is_some()
                        || collection.is_some()
                        || recursive
                        || !tags.is_empty()
                        || !item_types.is_empty();
                    match file {
                        Some(path) if !has_lib_filters => cmd_cite_list(&path, json),
                        Some(_) => Err(
                            "specify either a .docx <FILE> or library filters (--db/--bib/--library/--collection/--tag/--type), not both"
                                .to_string(),
                        ),
                        None if has_lib_filters => cmd_cite_search_with_bbt_and_library(
                            "",
                            limit,
                            db.as_deref(),
                            cfg.zotero_db_path.as_deref(),
                            bib.as_deref(),
                            &ZoteroSearchFilter {
                                collection,
                                recursive,
                                tags,
                                item_types,
                            },
                            false,
                            None,
                            library.as_deref(),
                            false,
                            json,
                        ),
                        None => Err(
                            "provide a .docx <FILE> or Zotero library filters (--db/--bib/--library/--collection/--tag/--type)"
                                .to_string(),
                        ),
                    }
                }
            }
            CiteCmd::Validate { file, json } => cmd_validate(&file, json),
            CiteCmd::Audit {
                file,
                db,
                bib,
                collection,
                library,
                check_db_uri_drift,
                json,
            } => cmd_cite_audit_in_library_with_options(
                &file,
                db.as_deref(),
                cfg.zotero_db_path.as_deref(),
                bib.as_deref(),
                collection.as_deref(),
                library.as_deref(),
                CitationAuditOptions { check_db_uri_drift },
                json,
            ),
            CiteCmd::Repair {
                file,
                unwrap_track_hazards,
                harden_bib_style,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_cite_repair_with_options(
                &file,
                output.as_deref(),
                wordx_cite::RepairOptions {
                    unwrap_track_hazards,
                },
                harden_bib_style,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            CiteCmd::Unlink {
                file,
                output,
                kinds,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_cite_unlink_with_opts(
                &file,
                &output,
                &kinds,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            CiteCmd::DbInfo {
                db,
                list_libraries,
                json,
            } => cmd_cite_db_info_with_opts(
                db.as_deref(),
                cfg.zotero_db_path.as_deref(),
                list_libraries,
                json,
            ),
            CiteCmd::Search {
                query,
                limit,
                db,
                bib,
                bbt,
                bbt_url,
                library,
                list_libraries,
                collection,
                recursive,
                tags,
                item_types,
                json,
            } => cmd_cite_search_with_bbt_and_library(
                &query,
                limit,
                db.as_deref(),
                cfg.zotero_db_path.as_deref(),
                bib.as_deref(),
                &ZoteroSearchFilter {
                    collection,
                    recursive,
                    tags,
                    item_types,
                },
                bbt,
                bbt_url.as_deref(),
                library.as_deref(),
                list_libraries,
                json,
            ),
            CiteCmd::Inject(args) => {
                let CiteInjectArgs {
                    file,
                    part,
                    note_id,
                    table,
                    row,
                    col,
                    para,
                    anchor,
                    after,
                    keys,
                    label,
                    display,
                    locator,
                    locator_label,
                    prefix,
                    suffix,
                    suppress_author,
                    item_specs,
                    mode,
                    db,
                    bib,
                    bbt,
                    bbt_url,
                    library,
                    style,
                    superscript,
                    output,
                    track,
                    author,
                    dry_run,
                    word_sync,
                    if_match,
                    json,
                } = *args;
                let parsed_mode = match mode.as_deref() {
                    Some(m) => parse_citation_mode(m),
                    None => Ok(cfg.citation_mode),
                };
                match parsed_mode {
                    Ok(m) => cmd_cite_inject_with_bbt_and_library(
                        &file,
                        output.as_deref(),
                        part.as_deref(),
                        note_id,
                        table,
                        row,
                        col,
                        para.as_deref(),
                        anchor.as_deref(),
                        after.as_deref(),
                        &keys,
                        label.as_deref(),
                        display.as_deref(),
                        locator.as_deref(),
                        locator_label.as_deref(),
                        prefix.as_deref(),
                        suffix.as_deref(),
                        suppress_author,
                        item_specs.as_deref(),
                        m,
                        db.as_deref(),
                        cfg.zotero_db_path.as_deref(),
                        bib.as_deref(),
                        bbt,
                        bbt_url.as_deref(),
                        library.as_deref(),
                        style.as_deref(),
                        superscript,
                        track,
                        author.as_deref().unwrap_or(&cfg.author),
                        make_commit(dry_run, word_sync, &cfg, if_match),
                        json,
                    ),
                    Err(e) => Err(e),
                }
            }
            CiteCmd::BibInit {
                file,
                after,
                style,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_cite_bib_init(
                &file,
                output.as_deref(),
                after.as_deref(),
                style.as_deref(),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            CiteCmd::Edit {
                file,
                field,
                append_keys,
                remove_keys,
                label,
                locator,
                prefix,
                suffix,
                suppress_author,
                item_specs,
                update_attrs,
                db,
                bib,
                library,
                allow_delete,
                commit,
                json,
            } => cmd_cite_edit_in_library_with_opts(
                &file,
                commit.output.as_deref(),
                &field,
                &append_keys,
                &remove_keys,
                locator.as_deref(),
                label.as_deref(),
                prefix.as_deref(),
                suffix.as_deref(),
                suppress_author,
                item_specs.as_deref(),
                update_attrs.as_deref(),
                db.as_deref(),
                cfg.zotero_db_path.as_deref(),
                bib.as_deref(),
                library.as_deref(),
                allow_delete,
                make_commit_args(&commit, &cfg),
                json,
            ),
            CiteCmd::Remove {
                file,
                fields,
                keys,
                track_args,
                no_sync_previews,
                no_trim_whitespace,
                style,
                commit,
                json,
            } => cmd_cite_remove(
                &file,
                commit.output.as_deref(),
                &fields,
                &keys,
                track_args.track,
                track_args.author.as_deref().unwrap_or(&cfg.author),
                no_sync_previews,
                no_trim_whitespace,
                style.as_deref(),
                make_commit_args(&commit, &cfg),
                json,
            ),
            CiteCmd::SyncPreview {
                file,
                style_mode,
                csl,
                styles_dir,
                with_bib,
                bilingual,
                author_case,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_cite_sync_preview_with_csl(
                &file,
                output.as_deref(),
                &style_mode,
                csl.as_deref(),
                styles_dir.as_deref(),
                with_bib,
                bilingual,
                &author_case,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            CiteCmd::SyncItemdata {
                file,
                from_json,
                detach_stale_uris,
                detach_uris,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_cite_sync_itemdata(
                &file,
                output.as_deref(),
                from_json.as_deref(),
                detach_stale_uris,
                detach_uris,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            CiteCmd::ExportBib {
                file,
                output,
                format,
                json,
            } => cmd_cite_export_bib(&file, output.as_deref(), format.as_deref(), json),
            CiteCmd::UpgradeTemp {
                file,
                db,
                bib,
                library,
                superscript,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_cite_upgrade_temp_in_library(
                &file,
                output.as_deref(),
                db.as_deref(),
                cfg.zotero_db_path.as_deref(),
                bib.as_deref(),
                library.as_deref(),
                superscript,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            CiteCmd::Relink {
                file,
                db,
                bib,
                library,
                style,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_cite_relink(
                &file,
                output.as_deref(),
                db.as_deref(),
                cfg.zotero_db_path.as_deref(),
                bib.as_deref(),
                library.as_deref(),
                style.as_deref(),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            CiteCmd::UnformatEndnote {
                file,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_cite_unformat_endnote(
                &file,
                output.as_deref(),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            CiteCmd::Prefs { action } => match action {
                CitePrefsCmd::Get { file, json } => cmd_cite_prefs_get(&file, json),
                CitePrefsCmd::Set {
                    file,
                    style,
                    locale,
                    has_bibliography,
                    delay_citation_updates,
                    automatic_journal_abbreviations,
                    store_references,
                    field_type,
                    note_type,
                    output,
                    dry_run,
                    word_sync,
                    if_match,
                    json,
                } => cmd_cite_prefs_set(
                    &file,
                    output.as_deref(),
                    &wordx_cite::ZoteroPrefsPatch {
                        style_id: style,
                        locale,
                        has_bibliography,
                        delay_citation_updates,
                        automatic_journal_abbreviations,
                        store_references,
                        field_type,
                        note_type,
                    },
                    make_commit(dry_run, word_sync, &cfg, if_match),
                    json,
                ),
            },
            CiteCmd::Styles { action } => match action {
                CiteStylesCmd::List {
                    format,
                    styles_dir,
                    builtin_only,
                    json,
                } => cmd_cite_styles_list(
                    styles_dir.as_deref(),
                    format.as_deref(),
                    builtin_only,
                    json,
                ),
                CiteStylesCmd::Search {
                    query,
                    remote,
                    source,
                    index_url,
                    allow_http,
                    styles_dir,
                    json,
                } => {
                    if remote {
                        cmd_cite_styles_search_remote(
                            &query,
                            styles_dir.as_deref(),
                            &wordx_cite::CslRemoteSearchOptions {
                                source,
                                index_url,
                                allow_http,
                                limit: 50,
                                configured_sources: cfg.to_csl_source_overrides(),
                            },
                            json,
                        )
                    } else {
                        cmd_cite_styles_search(&query, styles_dir.as_deref(), json)
                    }
                }
                CiteStylesCmd::Info {
                    style,
                    styles_dir,
                    json,
                } => cmd_cite_styles_info(&style, styles_dir.as_deref(), json),
                CiteStylesCmd::Install {
                    csl_file,
                    styles_dir,
                    dry_run,
                    json,
                } => cmd_cite_styles_install(&csl_file, styles_dir.as_deref(), dry_run, json),
                CiteStylesCmd::Fetch {
                    slug_or_url,
                    source,
                    repo_url,
                    allow_http,
                    styles_dir,
                    dry_run,
                    json,
                } => cmd_cite_styles_fetch(
                    &slug_or_url,
                    styles_dir.as_deref(),
                    &wordx_cite::CslFetchOptions {
                        source,
                        repo_url,
                        allow_http,
                        dry_run,
                        configured_sources: cfg.to_csl_source_overrides(),
                    },
                    json,
                ),
                CiteStylesCmd::Remove {
                    slug,
                    styles_dir,
                    dry_run,
                    json,
                } => cmd_cite_styles_remove(&slug, styles_dir.as_deref(), dry_run, json),
            },
            CiteCmd::Import {
                files,
                collection,
                tags,
                db,
                library,
                port,
                skip_duplicates,
                split_cjk_names,
                auto_language,
                dry_run,
                json,
            } => cmd_cite_import_with_opts(
                &files,
                &wordx_cite::CiteImportOptions {
                    collection,
                    tags,
                    db,
                    config_db: cfg.zotero_db_path.clone(),
                    port,
                    skip_duplicates,
                    split_cjk_names,
                    auto_language,
                    library,
                    dry_run,
                },
                json,
            ),
            CiteCmd::SwitchStyle {
                file,
                style,
                locale,
                sync_preview,
                with_bib,
                init_bib_after,
                styles_dir,
                auto_fetch,
                source,
                repo_url,
                allow_http,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_cite_switch_style(
                &file,
                output.as_deref(),
                &CiteSwitchStyleOptions {
                    style,
                    locale,
                    sync_preview,
                    with_bib,
                    init_bib_after,
                    styles_dir,
                    auto_fetch,
                    source,
                    repo_url,
                    allow_http,
                    configured_sources: cfg.to_csl_source_overrides(),
                    dry_run,
                    ..Default::default()
                },
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            CiteCmd::Merge {
                file,
                fields,
                adjacent,
                style_mode,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_cite_merge(
                &file,
                output.as_deref(),
                &fields,
                adjacent,
                style_mode.as_deref(),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
        },
        Commands::Math { action } => match action {
            MathCmd::Render {
                latex,
                display,
                inline,
            } => {
                let mode = if display {
                    Some(true)
                } else if inline {
                    Some(false)
                } else {
                    None
                };
                cmd_math_render_with_mode(&latex, mode)
            }
            MathCmd::InsertNumbered {
                file,
                after,
                before,
                latex,
                label,
                layout,
                seq,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_math_insert_numbered(
                &file,
                output.as_deref(),
                after.as_deref(),
                before.as_deref(),
                &latex,
                label.as_deref(),
                Some(&layout),
                seq,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            MathCmd::List {
                file,
                part,
                scope,
                json,
            } => cmd_math_list(&file, part.as_deref(), &scope.to_scope_query(), json),
            MathCmd::Replace {
                file,
                part,
                index,
                para,
                nth,
                find,
                latex,
                display,
                inline,
                track_args,
                commit,
                json,
            } => cmd_math_replace(
                &file,
                commit.output.as_deref(),
                part.as_deref(),
                index,
                para.as_deref(),
                nth,
                find.as_deref(),
                &latex,
                display,
                inline,
                track_args.track,
                track_args.author.as_deref().unwrap_or(&cfg.author),
                make_commit_args(&commit, &cfg),
                json,
            ),
            MathCmd::Delete {
                file,
                part,
                index,
                para,
                nth,
                find,
                track_args,
                commit,
                json,
            } => cmd_math_delete(
                &file,
                commit.output.as_deref(),
                part.as_deref(),
                index,
                para.as_deref(),
                nth,
                find.as_deref(),
                track_args.track,
                track_args.author.as_deref().unwrap_or(&cfg.author),
                make_commit_args(&commit, &cfg),
                json,
            ),
        },
        Commands::Locate {
            file,
            query,
            range,
            scope,
            json,
        } => cmd_locate_with_scope_and_bridge(
            &file,
            query.as_deref(),
            range.as_deref(),
            &scope.to_scope_query(),
            json,
            None,
        ),
        Commands::Figure { action } => match action {
            FigureCmd::List { file, json } => cmd_figure_list(&file, json),
            FigureCmd::Replace {
                file,
                figure,
                image,
                width_cm,
                height_cm,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_figure_replace(
                &file,
                output.as_deref(),
                figure,
                &image,
                width_cm,
                height_cm,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FigureCmd::Insert {
                file,
                image,
                para,
                anchor,
                width_cm,
                height_cm,
                caption,
                descr,
                wrap,
                align,
                h_align,
                name,
                no_keep_with_caption,
                caption_style,
                caption_font,
                caption_font_ea,
                caption_size,
                caption_bold,
                caption_italic,
                caption_align,
                commit,
                json,
            } => cmd_figure_insert_with_opts(
                &file,
                commit.output.as_deref(),
                &image,
                para.as_deref(),
                anchor.as_deref(),
                width_cm,
                height_cm,
                caption.as_deref(),
                descr.as_deref(),
                &wrap,
                align.as_deref().or(h_align.as_deref()).unwrap_or("center"),
                name.as_deref(),
                no_keep_with_caption,
                caption_style.as_deref(),
                caption_font.as_deref(),
                caption_font_ea.as_deref(),
                caption_size.as_deref(),
                caption_bold,
                caption_italic,
                caption_align.as_deref(),
                make_commit_args(&commit, &cfg),
                json,
            ),
            FigureCmd::Renumber {
                file,
                from,
                delta,
                map,
                cross_docs,
                output,
                track,
                author,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_figure_renumber(
                &file,
                output.as_deref(),
                from,
                delta,
                map.as_deref(),
                &cross_docs,
                track,
                author.as_deref().unwrap_or(&cfg.author),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FigureCmd::Sync { args } => cmd_figure_sync(
                &args.file,
                &args.to_cmd_opts(&cfg),
                make_commit_args(&args.commit, &cfg),
            ),
            FigureCmd::Reorder { args } => cmd_figure_reorder(
                &args.sync.file,
                &args.to_cmd_opts(&cfg),
                make_commit_args(&args.sync.commit, &cfg),
            ),
            FigureCmd::Link { args } => cmd_figure_link(
                &args.file,
                &args.to_cmd_opts(),
                make_commit_args(&args.commit, &cfg),
            ),
            FigureCmd::Props {
                file,
                index,
                rid,
                caption,
                descr,
                title,
                width_cm,
                width_pt,
                width_in,
                height_cm,
                scale,
                allow_overflow,
                wrap,
                align,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_figure_props(
                &file,
                output.as_deref(),
                index,
                rid.as_deref(),
                caption.as_deref(),
                descr.as_deref(),
                title.as_deref(),
                width_cm,
                width_pt,
                width_in,
                height_cm,
                scale,
                allow_overflow,
                wrap.as_deref(),
                align.as_deref(),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FigureCmd::Audit {
                file,
                source_dir,
                min_dpi,
                require_opaque,
                fix_overflow,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_figure_audit_with_opts(
                &file,
                output.as_deref(),
                source_dir.as_deref(),
                min_dpi,
                require_opaque,
                fix_overflow,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
        },
        Commands::Xref { action } => match action {
            XrefCmd::List { file, json } => cmd_xref_list(&file, json),
            XrefCmd::Sync(args) => args.execute(&cfg),
        },
        Commands::Eq { action } => match action {
            EqCmd::Sync(args) => args.execute(&cfg),
            EqCmd::Link {
                file,
                numbering,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_eq_link(
                &file,
                output.as_deref(),
                numbering.as_deref(),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
        },
        Commands::Diff {
            old,
            new,
            output,
            author,
            dry_run,
            word_sync,
            if_match,
            json,
        } => cmd_diff(
            &old,
            &new,
            &output,
            author.as_deref().unwrap_or(&cfg.author),
            make_commit(dry_run, word_sync, &cfg, if_match),
            json,
        ),
        Commands::Merge {
            base,
            parts,
            output,
            break_kind,
            preserve_styles,
            force,
            dry_run,
            word_sync,
            if_match,
            json,
        } => cmd_merge(
            &base,
            &parts,
            &output,
            &break_kind,
            preserve_styles,
            force,
            make_commit(dry_run, word_sync, &cfg, if_match),
            json,
        ),
        Commands::Split {
            file,
            out_dir,
            by,
            ranges,
            prefix,
            force,
            dry_run,
            if_match,
            json,
        } => cmd_split(
            &file,
            &out_dir,
            by.as_deref(),
            ranges.as_deref(),
            prefix.as_deref(),
            force,
            make_commit(dry_run, false, &cfg, if_match),
            json,
        ),
        Commands::Footnote { action } => match action {
            FootnoteCmd::List {
                file,
                endnote,
                json,
            } => cmd_footnote_list(&file, endnote, json),
            FootnoteCmd::Add {
                file,
                para,
                anchor,
                after,
                text,
                endnote,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_footnote_add(
                &file,
                output.as_deref(),
                para.as_deref(),
                anchor.as_deref(),
                after.as_deref(),
                &text,
                endnote,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FootnoteCmd::Delete {
                file,
                id,
                endnote,
                allow_citation_delete,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_footnote_delete(
                &file,
                output.as_deref(),
                id,
                endnote,
                allow_citation_delete,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FootnoteCmd::Convert {
                file,
                id,
                all,
                to,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_footnote_convert(
                &file,
                output.as_deref(),
                id,
                all,
                &to,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FootnoteCmd::Props {
                file,
                kind,
                section,
                restart,
                num_fmt,
                num_start,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_footnote_props(
                &file,
                output.as_deref(),
                &kind,
                section,
                restart.as_deref(),
                num_fmt.as_deref(),
                num_start,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
        },
        Commands::Sanitize {
            file,
            inspect_only,
            anonymize_authors,
            strip_rsids,
            prune_unused_media,
            fix_docpr_ids,
            strip_macros,
            strip_external_templates,
            strip_tracking_links,
            strip_hidden,
            clear_update_fields,
            strip_metadata,
            keep_metadata,
            commit,
            json,
        } => {
            let strip_metadata_opt = if strip_metadata {
                Some(true)
            } else if keep_metadata {
                Some(false)
            } else {
                None
            };
            cmd_sanitize_with_options(
                &file,
                commit.output.as_deref(),
                inspect_only,
                SanitizeOptions {
                    anonymize_authors: anonymize_authors.as_deref(),
                    strip_rsids,
                    prune_unused_media,
                    fix_docpr_ids,
                    security: SanitizeSecurityOptions {
                        strip_macros,
                        strip_external_templates,
                        strip_tracking_links,
                        strip_hidden_text: strip_hidden,
                        clear_update_fields,
                    },
                    strip_metadata: strip_metadata_opt,
                },
                make_commit_args(&commit, &cfg),
                json,
            )
        }
        Commands::Link { action } => match action {
            LinkCmd::List { file, part, json } => cmd_link_list(&file, part.as_deref(), json),
            LinkCmd::Add {
                file,
                para,
                anchor,
                target_text,
                url,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_link_add(
                &file,
                output.as_deref(),
                para.as_deref(),
                anchor.as_deref(),
                &target_text,
                &url,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            LinkCmd::Update {
                file,
                new_url,
                old_url,
                r_id,
                update_text,
                new_text,
                part,
                output,
                if_match,
                dry_run,
                json,
                word_sync,
            } => cmd_link_update(
                &file,
                output.as_deref(),
                old_url.as_deref(),
                r_id.as_deref(),
                &new_url,
                update_text,
                new_text.as_deref(),
                part.as_deref(),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            LinkCmd::Check { file, part, json } => cmd_link_check(&file, part.as_deref(), json),
        },
        Commands::Export { action } => match action {
            ExportCmd::Pdf { file, output, json } => cmd_export_pdf(&file, &output, json),
            ExportCmd::Pages {
                file,
                out_dir,
                dpi,
                json,
            } => cmd_export_pages(&file, &out_dir, dpi, json),
            ExportCmd::Md {
                file,
                output,
                extract_media,
                view,
                frontmatter,
                include_comments,
                section,
                json,
            } => cmd_export_md_with_opts(
                &file,
                output.as_deref(),
                extract_media.as_deref(),
                &view,
                frontmatter,
                include_comments,
                section.as_deref(),
                json,
            ),
        },
        Commands::List { action } => match action {
            ListCmd::Ls { file, json } => cmd_list_ls(&file, json),
            ListCmd::Add {
                file,
                kind,
                after,
                items,
                delimiter,
                num_id,
                restart,
                start,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_list_add(
                &file,
                output.as_deref(),
                &kind,
                after.as_deref(),
                &items,
                &delimiter,
                num_id,
                restart,
                start,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            ListCmd::Restart {
                file,
                range,
                start,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_list_restart(
                &file,
                output.as_deref(),
                &range,
                start,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
        },
        Commands::Header { action } => {
            dispatch_header_footer(action, HeaderFooterSlot::Header, &cfg)
        }
        Commands::Footer { action } => {
            dispatch_header_footer(action, HeaderFooterSlot::Footer, &cfg)
        }
        Commands::Sdt { action } => match action {
            SdtCmd::List { file, json } => cmd_sdt_list(&file, json),
            SdtCmd::Get {
                file,
                idx,
                id,
                tag,
                alias,
                json,
            } => cmd_sdt_get(
                &file,
                idx,
                id.as_deref(),
                tag.as_deref(),
                alias.as_deref(),
                json,
            ),
            SdtCmd::Set {
                file,
                idx,
                id,
                tag,
                alias,
                text,
                force,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_sdt_set(
                &file,
                output.as_deref(),
                idx,
                id.as_deref(),
                tag.as_deref(),
                alias.as_deref(),
                &text,
                force,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
        },
        Commands::Textbox { action } => match action {
            TextboxCmd::List { file, part, json } => cmd_textbox_list(&file, part.as_deref(), json),
            TextboxCmd::Read {
                file,
                part,
                idx,
                id,
                name,
                anchor,
                json,
            } => cmd_textbox_read(
                &file,
                part.as_deref(),
                idx,
                id.as_deref(),
                name.as_deref(),
                anchor.as_deref(),
                json,
            ),
            TextboxCmd::ReplaceText {
                file,
                part,
                idx,
                id,
                name,
                anchor,
                old,
                new,
                all,
                plain,
                track,
                author,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_textbox_replace_text(
                &file,
                output.as_deref(),
                part.as_deref(),
                idx,
                id.as_deref(),
                name.as_deref(),
                anchor.as_deref(),
                old.as_deref(),
                &new,
                all,
                plain,
                track,
                author.as_deref().unwrap_or(&cfg.author),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
        },
        Commands::Bookmark { action } => match action {
            BookmarkCmd::List { file, all, json } => cmd_bookmark_list(&file, all, json),
            BookmarkCmd::Add {
                file,
                para,
                anchor,
                name,
                text,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_bookmark_add(
                &file,
                output.as_deref(),
                para.as_deref(),
                anchor.as_deref(),
                &name,
                text.as_deref(),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            BookmarkCmd::Delete {
                file,
                name,
                id,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_bookmark_delete(
                &file,
                output.as_deref(),
                name.as_deref(),
                id.as_deref(),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
        },
        Commands::Template { action } => match action {
            TemplateCmd::Inspect {
                file,
                include_sdt,
                json,
            } => cmd_template_inspect(&file, include_sdt, json),
            TemplateCmd::Fill {
                file,
                data,
                output,
                strict,
                rich,
                track,
                author,
                include_sdt,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_template_fill(
                &file,
                output.as_deref(),
                &data,
                strict,
                rich,
                track,
                author.as_deref().unwrap_or(&cfg.author),
                include_sdt,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
        },
        Commands::Meta { action } => match action {
            MetaCmd::Get { file, json } => cmd_meta_get(&file, json),
            MetaCmd::Set(args) => {
                let MetaSetArgs {
                    file,
                    title,
                    creator,
                    subject,
                    description,
                    keywords,
                    category,
                    last_modified_by,
                    company,
                    manager,
                    custom,
                    output,
                    dry_run,
                    word_sync,
                    if_match,
                    json,
                } = *args;
                let parsed_custom = parse_custom_kv_args(&custom);
                match parsed_custom {
                    Ok(pairs) => cmd_meta_set(
                        &file,
                        output.as_deref(),
                        wordx_review::MetaSetSpec {
                            title,
                            creator,
                            subject,
                            description,
                            keywords,
                            category,
                            last_modified_by,
                            company,
                            manager,
                            custom: pairs,
                        },
                        make_commit(dry_run, word_sync, &cfg, if_match),
                        json,
                    ),
                    Err(e) => Err(e),
                }
            }
        },
        Commands::Style { action } => match action {
            StyleCmd::Import(args) => args.execute(&cfg),
        },
        Commands::Chart { action } => match action {
            ChartCmd::List { file, json } => cmd_chart_list(&file, json),
            ChartCmd::Inspect { file, index, json } => cmd_chart_inspect(&file, &index, json),
            ChartCmd::UpdateData {
                file,
                index,
                title,
                series,
                series_name,
                values,
                categories,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_chart_update_data(
                &file,
                output.as_deref(),
                &index,
                title,
                series,
                series_name,
                values.as_deref(),
                categories.as_deref(),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
        },
        Commands::Protect { action } => match action {
            ProtectCmd::Get { file, json } => cmd_protect_get(&file, json),
            ProtectCmd::Set {
                file,
                mode,
                password,
                current_password,
                formatting,
                force,
                commit,
                json,
            } => cmd_protect_set(
                &file,
                commit.output.as_deref(),
                &mode,
                password.as_deref(),
                current_password.as_deref(),
                formatting,
                force,
                make_commit(commit.dry_run, commit.word_sync, &cfg, commit.if_match),
                json,
            ),
            ProtectCmd::Clear {
                file,
                password,
                force,
                commit,
                json,
            } => cmd_protect_clear(
                &file,
                commit.output.as_deref(),
                password.as_deref(),
                force,
                make_commit(commit.dry_run, commit.word_sync, &cfg, commit.if_match),
                json,
            ),
        },
        Commands::Sync { action } => match action {
            SyncCmd::Fields(args) => args.execute(&cfg),
            SyncCmd::Frontmatter(args) => return finish_cli_result(args.execute(&cfg)),
            SyncCmd::Tables { args } => cmd_table_sync(
                &args.file,
                &args.to_cmd_opts(&cfg),
                make_commit_args(&args.commit, &cfg),
            ),
            SyncCmd::Figures { args } => cmd_figure_sync(
                &args.file,
                &args.to_cmd_opts(&cfg),
                make_commit_args(&args.commit, &cfg),
            ),
            SyncCmd::Xref(args) => args.execute(&cfg),
            SyncCmd::Eq(args) => args.execute(&cfg),
        },
        Commands::SyncFields {
            file,
            offline_cite_preview,
            cite_style,
            word_refresh,
            zotero_refresh,
            zotero_port,
            update_fields_on_open,
            output,
            dry_run,
            word_sync,
            if_match,
            json,
        } => cmd_sync_fields(
            &file,
            output.as_deref(),
            offline_cite_preview,
            cite_style.as_deref(),
            word_refresh,
            zotero_refresh,
            zotero_port,
            update_fields_on_open,
            make_commit(dry_run, word_sync, &cfg, if_match),
            json,
        ),
        Commands::SyncFrontmatter {
            source,
            targets,
            paragraphs,
            check_only,
            output_dir,
            dry_run,
            word_sync,
            if_match,
            json,
        } => {
            return finish_cli_result(
                cmd_sync_frontmatter(
                    &source,
                    &targets,
                    paragraphs,
                    check_only,
                    output_dir.as_deref(),
                    make_commit(dry_run, word_sync, &cfg, if_match),
                    json,
                )
                .map_err(|err| (err.exit_code(), err.to_string())),
            );
        }
        Commands::Doctor { json } => cmd_doctor(json, cli.ignore_config),
        Commands::Undo {
            file,
            dry_run,
            if_match,
            word_sync,
            json,
        } => cmd_undo(&file, if_match.as_deref(), dry_run, word_sync, json),
        Commands::Completions { shell } => {
            let bytes = render_completions(shell.into());
            output::write_stdout_bytes(&bytes)
                .map(|_| ())
                .map_err(|e| format!("failed writing completions: {e}"))
        }
        Commands::Mcp {
            allow_dirs,
            allow_read_dirs,
            allow_write_dirs,
            read_only,
            author,
            toolsets,
            untrusted_fence,
            no_overwrite,
        } => mcp::cmd_mcp(
            &allow_dirs,
            &allow_read_dirs,
            &allow_write_dirs,
            read_only,
            author.as_deref(),
            &toolsets,
            untrusted_fence,
            no_overwrite,
            &cfg,
        ),
        Commands::Setup {
            client,
            config_path,
            skill_dir,
            skip_skill,
            force,
            dry_run,
            json,
            allow_dirs,
            allow_read_dirs,
            allow_write_dirs,
            read_only,
            author,
            toolsets,
            untrusted_fence,
            no_overwrite,
        } => setup_cmds::cmd_setup(setup_cmds::SetupOptions {
            client,
            config_path,
            skill_dir,
            skip_skill,
            force,
            no_backup: cli.no_backup,
            dry_run,
            json,
            allow_dirs,
            allow_read_dirs,
            allow_write_dirs,
            read_only,
            author,
            toolsets,
            untrusted_fence,
            no_overwrite,
        }),
    };

    finish_cli_result(result.map_err(|err| (classify_error_exit_code(&err), err)))
}

fn finish_cli_result(result: Result<(), (u8, String)>) -> u8 {
    match result {
        Ok(()) => {
            if let Err(err) = output::flush_stdout_ignoring_broken_pipe() {
                use std::io::Write;
                let _ = writeln!(std::io::stderr(), "error: failed flushing stdout: {err}");
                return EXIT_RUNTIME_ERROR;
            }
            EXIT_OK
        }
        Err((code, err)) => {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "error: {}",
                output::escape_terminal_multiline(&err)
            );
            code
        }
    }
}

fn dispatch_header_footer(
    action: HeaderFooterCmd,
    slot: HeaderFooterSlot,
    cfg: &WordxConfig,
) -> Result<(), String> {
    match action {
        HeaderFooterCmd::List { file, json } => cmd_header_footer_list(&file, slot, json),
        HeaderFooterCmd::Set {
            file,
            section,
            kind,
            text,
            align,
            page_num,
            num_pages,
            style_ref,
            title_pg,
            even_odd,
            output,
            dry_run,
            word_sync,
            if_match,
            json,
        } => cmd_header_footer_set(
            &file,
            output.as_deref(),
            section,
            slot,
            &kind,
            text.as_deref(),
            align.as_deref(),
            page_num,
            num_pages,
            style_ref.as_deref(),
            title_pg,
            even_odd,
            make_commit(dry_run, word_sync, cfg, if_match),
            json,
        ),
        HeaderFooterCmd::Unlink {
            file,
            section,
            kind,
            output,
            dry_run,
            word_sync,
            if_match,
            json,
        } => cmd_header_footer_unlink(
            &file,
            output.as_deref(),
            section,
            slot,
            &kind,
            make_commit(dry_run, word_sync, cfg, if_match),
            json,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_non_empty_shell_completions_for_all_shells() {
        for shell in [Shell::Bash, Shell::Zsh, Shell::Fish, Shell::PowerShell] {
            let bytes = render_completions(shell);
            let s = String::from_utf8(bytes).unwrap();
            assert!(!s.trim().is_empty(), "empty completion for {shell:?}");
            assert!(
                s.contains("wordx"),
                "missing 'wordx' in {shell:?} completion"
            );
        }
    }

    #[test]
    fn parses_ignore_config_sync_frontmatter_flags_and_documents_exit_codes() {
        let handle = std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let mut cmd = Cli::command();
                let help = cmd.render_help().to_string();
                for code in ["0", "1", "2", "3", "4"] {
                    assert!(
                        help.contains(&format!("  {code}  ")),
                        "root --help missing exit code {code}: {help}"
                    );
                }

                let cli = Cli::try_parse_from([
                    "wordx",
                    "--ignore-config",
                    "sync-frontmatter",
                    "master.docx",
                    "ch1.docx",
                    "ch2.docx",
                    "--word-sync",
                    "--output-dir",
                    "synced_out",
                ])
                .unwrap();
                assert!(cli.ignore_config);
                match cli.command {
                    Commands::SyncFrontmatter {
                        source,
                        targets,
                        word_sync,
                        output_dir,
                        ..
                    } => {
                        assert_eq!(source, PathBuf::from("master.docx"));
                        assert_eq!(
                            targets,
                            vec![PathBuf::from("ch1.docx"), PathBuf::from("ch2.docx")]
                        );
                        assert!(word_sync);
                        assert_eq!(output_dir, Some(PathBuf::from("synced_out")));
                    }
                    _ => panic!("expected Commands::SyncFrontmatter"),
                }
            })
            .unwrap();
        handle.join().unwrap();
    }

    #[test]
    fn parses_sync_fields_word_sync_flag() {
        // Large clap `Commands` enum in unoptimized builds exceeds Windows' default 2 MiB test stack.
        let handle = std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let default_cli =
                    Cli::try_parse_from(["wordx", "sync-fields", "paper.docx"]).unwrap();
                match default_cli.command {
                    Commands::SyncFields {
                        word_sync,
                        word_refresh,
                        dry_run,
                        ..
                    } => {
                        assert!(!word_sync);
                        assert!(!word_refresh);
                        assert!(!dry_run);
                    }
                    _ => panic!("expected Commands::SyncFields"),
                }

                let synced_cli = Cli::try_parse_from([
                    "wordx",
                    "sync-fields",
                    "paper.docx",
                    "--word-sync",
                    "--word-refresh",
                    "--dry-run",
                ])
                .unwrap();
                match synced_cli.command {
                    Commands::SyncFields {
                        word_sync,
                        word_refresh,
                        dry_run,
                        ..
                    } => {
                        assert!(word_sync);
                        assert!(word_refresh);
                        assert!(dry_run);
                    }
                    _ => panic!("expected Commands::SyncFields"),
                }
            })
            .unwrap();
        handle.join().unwrap();
    }

    #[test]
    fn mcp_cli_parses_no_overwrite_flag() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                use clap::CommandFactory;
                let mcp_cmd = Cli::command();
                let mcp_sub = mcp_cmd.find_subcommand("mcp").unwrap();
                assert!(
                    mcp_sub
                        .get_arguments()
                        .any(|a| a.get_long() == Some("no-overwrite"))
                );

                let cli = Cli::try_parse_from(["wordx", "mcp", "--no-overwrite"]).unwrap();
                assert!(matches!(
                    cli.command,
                    Commands::Mcp {
                        no_overwrite: true,
                        ..
                    }
                ));
                let split_cli = Cli::try_parse_from([
                    "wordx",
                    "mcp",
                    "--allow-read-dir",
                    "refs",
                    "--allow-write-dir",
                    "out",
                    "--author",
                    "Review Bot",
                ])
                .unwrap();
                match split_cli.command {
                    Commands::Mcp {
                        allow_dirs,
                        allow_read_dirs,
                        allow_write_dirs,
                        author,
                        ..
                    } => {
                        assert!(allow_dirs.is_empty());
                        assert_eq!(allow_read_dirs, vec![PathBuf::from("refs")]);
                        assert_eq!(allow_write_dirs, vec![PathBuf::from("out")]);
                        assert_eq!(author.as_deref(), Some("Review Bot"));
                    }
                    _ => panic!("expected Commands::Mcp"),
                }
                let default_cli = Cli::try_parse_from(["wordx", "mcp"]).unwrap();
                assert!(matches!(
                    default_cli.command,
                    Commands::Mcp {
                        no_overwrite: false,
                        author: None,
                        ..
                    }
                ));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn setup_cli_parses_client_overrides_and_mcp_sandbox_flags() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let cli = Cli::try_parse_from([
                    "wordx",
                    "--no-backup",
                    "setup",
                    "--client",
                    "claude-code",
                    "--config-path",
                    "custom/mcp.json",
                    "--skill-dir",
                    "custom/skills/wordx",
                    "--skip-skill",
                    "--force",
                    "--dry-run",
                    "--json",
                    "--allow-dir",
                    "workspace",
                    "--allow-read-dir",
                    "refs",
                    "--allow-write-dir",
                    "out",
                    "--read-only",
                    "--author",
                    "Review Bot",
                    "--toolset",
                    "core,cite",
                    "--untrusted-fence",
                    "--no-overwrite",
                ])
                .unwrap();
                assert!(cli.no_backup);
                match cli.command {
                    Commands::Setup {
                        client,
                        config_path,
                        skill_dir,
                        skip_skill,
                        force,
                        dry_run,
                        json,
                        allow_dirs,
                        allow_read_dirs,
                        allow_write_dirs,
                        read_only,
                        author,
                        toolsets,
                        untrusted_fence,
                        no_overwrite,
                    } => {
                        assert_eq!(client, setup_cmds::SetupClient::ClaudeCode);
                        assert_eq!(config_path, Some(PathBuf::from("custom/mcp.json")));
                        assert_eq!(skill_dir, Some(PathBuf::from("custom/skills/wordx")));
                        assert!(skip_skill);
                        assert!(force);
                        assert!(dry_run);
                        assert!(json);
                        assert_eq!(allow_dirs, vec![PathBuf::from("workspace")]);
                        assert_eq!(allow_read_dirs, vec![PathBuf::from("refs")]);
                        assert_eq!(allow_write_dirs, vec![PathBuf::from("out")]);
                        assert!(read_only);
                        assert_eq!(author.as_deref(), Some("Review Bot"));
                        assert_eq!(toolsets, vec!["core".to_string(), "cite".to_string()]);
                        assert!(untrusted_fence);
                        assert!(no_overwrite);
                    }
                    _ => panic!("expected Commands::Setup"),
                }

                for (arg, expected) in [
                    ("claude-code", setup_cmds::SetupClient::ClaudeCode),
                    ("cursor", setup_cmds::SetupClient::Cursor),
                    ("antigravity", setup_cmds::SetupClient::Antigravity),
                    ("claude-desktop", setup_cmds::SetupClient::ClaudeDesktop),
                ] {
                    let parsed = Cli::try_parse_from(["wordx", "setup", "--client", arg]).unwrap();
                    assert!(!parsed.no_backup);
                    match parsed.command {
                        Commands::Setup {
                            client,
                            skip_skill,
                            force,
                            dry_run,
                            json,
                            ..
                        } => {
                            assert_eq!(client, expected);
                            assert!(!skip_skill);
                            assert!(!force);
                            assert!(!dry_run);
                            assert!(!json);
                        }
                        _ => panic!("expected Commands::Setup"),
                    }
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn undo_cli_parses_command_and_restore_backup_alias() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let cli = Cli::try_parse_from([
                    "wordx",
                    "undo",
                    "paper.docx",
                    "--dry-run",
                    "--if-match",
                    "abc123",
                    "--word-sync",
                    "--json",
                ])
                .unwrap();
                match cli.command {
                    Commands::Undo {
                        file,
                        dry_run,
                        if_match,
                        word_sync,
                        json,
                    } => {
                        assert_eq!(file, PathBuf::from("paper.docx"));
                        assert!(dry_run);
                        assert_eq!(if_match.as_deref(), Some("abc123"));
                        assert!(word_sync);
                        assert!(json);
                    }
                    _ => panic!("expected Commands::Undo"),
                }

                let alias_cli =
                    Cli::try_parse_from(["wordx", "restore-backup", "paper.docx", "--word-sync"])
                        .unwrap();
                match alias_cli.command {
                    Commands::Undo {
                        file,
                        dry_run,
                        if_match,
                        word_sync,
                        json,
                    } => {
                        assert_eq!(file, PathBuf::from("paper.docx"));
                        assert!(!dry_run);
                        assert_eq!(if_match, None);
                        assert!(word_sync);
                        assert!(!json);
                    }
                    _ => panic!("expected Commands::Undo via restore-backup alias"),
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn cli_parses_ranges_lists_pt_spacing_fit_text_clear_char_spacing_and_batch_help() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                use clap::CommandFactory;

                // 1. --range p1-p3
                let read_cli =
                    Cli::try_parse_from(["wordx", "read", "paper.docx", "--range", "p1-p3"])
                        .unwrap();
                match read_cli.command {
                    Commands::Read { range, .. } => assert_eq!(range.as_deref(), Some("p1-p3")),
                    _ => panic!("expected Commands::Read"),
                }

                // 2. --para p0,p2 and --clear-char-spacing on format text
                let fmt_text_cli = Cli::try_parse_from([
                    "wordx",
                    "format",
                    "text",
                    "paper.docx",
                    "--para",
                    "p0,p2",
                    "--clear-char-spacing",
                ])
                .unwrap();
                match fmt_text_cli.command {
                    Commands::Format {
                        action:
                            FormatCmd::Text {
                                scope,
                                clear_char_spacing,
                                ..
                            },
                    } => {
                        assert_eq!(scope.para, vec!["p0,p2".to_string()]);
                        assert!(clear_char_spacing);
                    }
                    _ => panic!("expected FormatCmd::Text"),
                }

                // 3. --space-before 0pt on format para
                let fmt_para_cli = Cli::try_parse_from([
                    "wordx",
                    "format",
                    "para",
                    "paper.docx",
                    "--range",
                    "p1-p3",
                    "--space-before",
                    "0pt",
                ])
                .unwrap();
                match fmt_para_cli.command {
                    Commands::Format {
                        action:
                            FormatCmd::Para {
                                range,
                                space_before,
                                ..
                            },
                    } => {
                        assert_eq!(range.as_deref(), Some("p1-p3"));
                        assert_eq!(space_before.as_deref(), Some("0pt"));
                    }
                    _ => panic!("expected FormatCmd::Para"),
                }

                // 4. --rows 1-3 and --fit-text false on table props
                let tbl_cli = Cli::try_parse_from([
                    "wordx",
                    "table",
                    "props",
                    "paper.docx",
                    "--rows",
                    "1-3",
                    "--fit-text",
                    "false",
                ])
                .unwrap();
                match tbl_cli.command {
                    Commands::Table {
                        action: TableCmd::Props { rows, fit_text, .. },
                    } => {
                        assert_eq!(rows.as_deref(), Some("1-3"));
                        assert_eq!(fit_text, Some(false));
                    }
                    _ => panic!("expected TableCmd::Props"),
                }

                // 5. batch --help contains JSON example & format --include-tables clarifies --all
                let mut cmd = Cli::command();
                let batch_help = cmd
                    .find_subcommand_mut("batch")
                    .unwrap()
                    .render_help()
                    .to_string();
                assert!(batch_help.contains(r#"{"ops":["#), "{batch_help}");
                assert!(batch_help.contains("replace_text"), "{batch_help}");
                assert!(batch_help.contains("format_para"), "{batch_help}");

                let fmt_sub = cmd.find_subcommand_mut("format").unwrap();
                for sub_name in ["text", "para"] {
                    let sub_help = fmt_sub
                        .find_subcommand_mut(sub_name)
                        .unwrap()
                        .render_help()
                        .to_string();
                    assert!(
                        sub_help.contains("--para and --range already target table paragraphs"),
                        "missing clarified --include-tables help in format {sub_name}: {sub_help}"
                    );
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn cli_parses_indent_heading_scope_font_and_cite_flags_and_conflicts() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                // format para --first-line conflicts with --hanging
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "format",
                        "para",
                        "paper.docx",
                        "--all",
                        "--first-line",
                        "2ch",
                        "--hanging",
                        "2ch",
                    ])
                    .is_err(),
                    "expected --first-line and --hanging conflict"
                );
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "format",
                        "para",
                        "paper.docx",
                        "--all",
                        "--first-line",
                        "2ch",
                    ])
                    .is_ok()
                );
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "format",
                        "para",
                        "paper.docx",
                        "--all",
                        "--hanging",
                        "2ch",
                    ])
                    .is_ok()
                );

                // edit insert-after / insert-before --preserve-heading-props
                let ins_after = Cli::try_parse_from([
                    "wordx",
                    "edit",
                    "insert-after",
                    "paper.docx",
                    "--para",
                    "p0",
                    "--text",
                    "Body text",
                    "--preserve-heading-props",
                ])
                .unwrap();
                match ins_after.command {
                    Commands::Edit {
                        action: EditCmd::InsertAfter { args },
                    } => assert!(args.preserve_heading_props),
                    _ => panic!("expected EditCmd::InsertAfter"),
                }
                let ins_before = Cli::try_parse_from([
                    "wordx",
                    "edit",
                    "insert-before",
                    "paper.docx",
                    "--para",
                    "p0",
                    "--text",
                    "Lead text",
                ])
                .unwrap();
                match ins_before.command {
                    Commands::Edit {
                        action: EditCmd::InsertBefore { args },
                    } => assert!(!args.preserve_heading_props),
                    _ => panic!("expected EditCmd::InsertBefore"),
                }

                // read --para parses and composes cleanly with --range and --section
                let read_para = Cli::try_parse_from([
                    "wordx",
                    "read",
                    "paper.docx",
                    "--para",
                    "p10,p14,p20-p22",
                    "--range",
                    "p0-p30",
                    "--section",
                    "Methods",
                    "--format",
                    "json",
                ])
                .unwrap();
                match read_para.command {
                    Commands::Read { scope, range, .. } => {
                        assert_eq!(scope.para, vec!["p10,p14,p20-p22".to_string()]);
                        assert_eq!(scope.section.as_deref(), Some("Methods"));
                        assert_eq!(range.as_deref(), Some("p0-p30"));
                    }
                    _ => panic!("expected Commands::Read"),
                }

                // format text --replace-font, format fonts --clean-unused,
                // format bib-style --size/--keep-next-bilingual, cite sync-preview --author-case,
                // cite audit --check-db-uri-drift, cite sync-itemdata
                let rf_cli = Cli::try_parse_from([
                    "wordx",
                    "format",
                    "text",
                    "paper.docx",
                    "--replace-font",
                    "OldFont=SimSun",
                    "--dry-run",
                ])
                .unwrap();
                match rf_cli.command {
                    Commands::Format {
                        action:
                            FormatCmd::Text {
                                replace_font,
                                commit,
                                ..
                            },
                    } => {
                        assert_eq!(replace_font.as_deref(), Some("OldFont=SimSun"));
                        assert!(commit.dry_run);
                    }
                    _ => panic!("expected FormatCmd::Text"),
                }

                let fonts_cli = Cli::try_parse_from([
                    "wordx",
                    "format",
                    "fonts",
                    "paper.docx",
                    "--clean-unused",
                    "-o",
                    "out.docx",
                    "--dry-run",
                    "--json",
                ])
                .unwrap();
                match fonts_cli.command {
                    Commands::Format {
                        action:
                            FormatCmd::Fonts {
                                clean_unused,
                                output,
                                dry_run,
                                json,
                                ..
                            },
                    } => {
                        assert!(clean_unused);
                        assert_eq!(output, Some(PathBuf::from("out.docx")));
                        assert!(dry_run);
                        assert!(json);
                    }
                    _ => panic!("expected FormatCmd::Fonts"),
                }

                let bib_cli = Cli::try_parse_from([
                    "wordx",
                    "format",
                    "bib-style",
                    "paper.docx",
                    "--size",
                    "六号",
                    "--keep-next-bilingual",
                ])
                .unwrap();
                match bib_cli.command {
                    Commands::Format {
                        action:
                            FormatCmd::BibStyle {
                                size,
                                keep_next_bilingual,
                                ..
                            },
                    } => {
                        assert_eq!(size.as_deref(), Some("六号"));
                        assert!(keep_next_bilingual);
                    }
                    _ => panic!("expected FormatCmd::BibStyle"),
                }

                let sp_cli = Cli::try_parse_from([
                    "wordx",
                    "cite",
                    "sync-preview",
                    "paper.docx",
                    "--with-bib",
                    "--bilingual",
                    "--author-case",
                    "title",
                ])
                .unwrap();
                match sp_cli.command {
                    Commands::Cite {
                        action:
                            CiteCmd::SyncPreview {
                                with_bib,
                                bilingual,
                                author_case,
                                ..
                            },
                    } => {
                        assert!(with_bib);
                        assert!(bilingual);
                        assert_eq!(author_case, "title");
                    }
                    _ => panic!("expected CiteCmd::SyncPreview"),
                }

                let audit_cli = Cli::try_parse_from([
                    "wordx",
                    "cite",
                    "audit",
                    "paper.docx",
                    "--check-db-uri-drift",
                    "--json",
                ])
                .unwrap();
                match audit_cli.command {
                    Commands::Cite {
                        action:
                            CiteCmd::Audit {
                                check_db_uri_drift,
                                json,
                                ..
                            },
                    } => {
                        assert!(check_db_uri_drift);
                        assert!(json);
                    }
                    _ => panic!("expected CiteCmd::Audit"),
                }

                let sid_cli = Cli::try_parse_from([
                    "wordx",
                    "cite",
                    "sync-itemdata",
                    "paper.docx",
                    "--from-json",
                    "items.json",
                    "--detach-stale-uris",
                    "--detach-uris",
                    "KEY1,KEY2",
                    "--dry-run",
                    "--json",
                ])
                .unwrap();
                match sid_cli.command {
                    Commands::Cite {
                        action:
                            CiteCmd::SyncItemdata {
                                from_json,
                                detach_stale_uris,
                                detach_uris,
                                dry_run,
                                json,
                                ..
                            },
                    } => {
                        assert_eq!(from_json, Some(PathBuf::from("items.json")));
                        assert!(detach_stale_uris);
                        assert_eq!(detach_uris, vec!["KEY1".to_string(), "KEY2".to_string()]);
                        assert!(dry_run);
                        assert!(json);
                    }
                    _ => panic!("expected CiteCmd::SyncItemdata"),
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn cli_parses_extended_flags_scopes_math_cite_figure_and_validates_command_tree() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                use clap::CommandFactory;

                // Validate entire clap Command tree (no duplicate flags or invalid conflicts).
                Cli::command().debug_assert();

                // sanitize --strip-metadata / --keep-metadata mutual exclusion
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "sanitize",
                        "paper.docx",
                        "--strip-metadata",
                        "--keep-metadata",
                    ])
                    .is_err()
                );
                let san_cli = Cli::try_parse_from([
                    "wordx",
                    "sanitize",
                    "paper.docx",
                    "--prune-unused-media",
                    "--keep-metadata",
                    "--no-backup",
                ])
                .unwrap();
                assert!(san_cli.no_backup);
                match san_cli.command {
                    Commands::Sanitize {
                        keep_metadata,
                        strip_metadata,
                        ..
                    } => {
                        assert!(keep_metadata);
                        assert!(!strip_metadata);
                    }
                    _ => panic!("expected Commands::Sanitize"),
                }

                // format compat
                let compat_cli = Cli::try_parse_from([
                    "wordx",
                    "format",
                    "compat",
                    "paper.docx",
                    "--upgrade",
                    "15",
                    "--dry-run",
                    "--json",
                ])
                .unwrap();
                match compat_cli.command {
                    Commands::Format {
                        action:
                            FormatCmd::Compat {
                                upgrade,
                                commit,
                                json,
                                ..
                            },
                    } => {
                        assert_eq!(upgrade, Some(15));
                        assert!(commit.dry_run);
                        assert!(json);
                    }
                    _ => panic!("expected FormatCmd::Compat"),
                }

                // format para --clear-tabs + --help mentions atleast:<N>pt & tw
                let fp_cli = Cli::try_parse_from([
                    "wordx",
                    "format",
                    "para",
                    "paper.docx",
                    "--section",
                    "Methods",
                    "--clear-tabs",
                    "--line-spacing",
                    "atleast:20pt",
                ])
                .unwrap();
                match fp_cli.command {
                    Commands::Format {
                        action:
                            FormatCmd::Para {
                                scope,
                                clear_tabs,
                                line_spacing,
                                ..
                            },
                    } => {
                        assert_eq!(scope.section.as_deref(), Some("Methods"));
                        assert!(clear_tabs);
                        assert_eq!(line_spacing.as_deref(), Some("atleast:20pt"));
                    }
                    _ => panic!("expected FormatCmd::Para"),
                }
                let mut cmd = Cli::command();
                let para_help = cmd
                    .find_subcommand_mut("format")
                    .unwrap()
                    .find_subcommand_mut("para")
                    .unwrap()
                    .render_help()
                    .to_string();
                assert!(para_help.contains("atleast:"), "{para_help}");
                assert!(para_help.contains("tw"), "{para_help}");

                // format math, search, lint, locate, review list ScopeFilterArgs
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "format",
                        "math",
                        "paper.docx",
                        "--para",
                        "p1..p4",
                        "--section",
                        "Model",
                        "--fix-minus",
                        "--only-minus",
                    ])
                    .is_ok()
                );
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "search",
                        "paper.docx",
                        "signal",
                        "--para",
                        "p0",
                        "--para",
                        "p2",
                        "--body-only",
                    ])
                    .is_ok()
                );
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "lint",
                        "paper.docx",
                        "--section",
                        "Discussion",
                        "--headings-only",
                        "--json",
                    ])
                    .is_ok()
                );
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "locate",
                        "paper.docx",
                        "--para",
                        "p1,p3",
                        "--tables-only",
                    ])
                    .is_ok()
                );
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "review",
                        "list",
                        "paper.docx",
                        "--para",
                        "p0..p5",
                        "--contains",
                        "flux",
                    ])
                    .is_ok()
                );

                // math render/list/replace/delete, cite remove/edit --allow-delete, edit split-para
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "math",
                        "render",
                        "x^2",
                        "--display",
                        "--inline",
                    ])
                    .is_err()
                );
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "math",
                        "replace",
                        "paper.docx",
                        "--para",
                        "p1",
                        "--nth",
                        "0",
                        "--latex",
                        "$y^2$",
                        "--track",
                        "--author",
                        "Reviewer",
                    ])
                    .is_ok()
                );
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "math",
                        "delete",
                        "paper.docx",
                        "--index",
                        "0",
                        "--track",
                    ])
                    .is_ok()
                );
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "cite",
                        "remove",
                        "paper.docx",
                        "--field",
                        "0",
                        "--key",
                        "KEY1",
                        "--track",
                        "--no-sync-previews",
                        "--no-trim-whitespace",
                    ])
                    .is_ok()
                );
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "cite",
                        "edit",
                        "paper.docx",
                        "--field",
                        "0",
                        "--remove-keys",
                        "KEY1",
                        "--allow-delete",
                    ])
                    .is_ok()
                );
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "edit",
                        "split-para",
                        "paper.docx",
                        "--para",
                        "p0",
                        "--after",
                        "First.",
                        "--before",
                        "Second.",
                    ])
                    .is_err()
                );
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "edit",
                        "split-para",
                        "paper.docx",
                        "--para",
                        "p0",
                        "--after",
                        "First.",
                        "--occurrence",
                        "1",
                        "--track",
                        "--author",
                        "Editor",
                    ])
                    .is_ok()
                );

                // figure insert extended caption/align/name flags
                let fig_cli = Cli::try_parse_from([
                    "wordx",
                    "figure",
                    "insert",
                    "paper.docx",
                    "--image",
                    "fig1.png",
                    "--caption",
                    "Fig. 1 | Overview.",
                    "--caption-style",
                    "Caption",
                    "--caption-font",
                    "Times New Roman",
                    "--caption-font-ea",
                    "宋体",
                    "--caption-size",
                    "10pt",
                    "--caption-bold",
                    "--caption-italic=false",
                    "--caption-align",
                    "center",
                    "--align",
                    "left",
                    "--name",
                    "plot",
                    "--no-keep-with-caption",
                ])
                .unwrap();
                match fig_cli.command {
                    Commands::Figure {
                        action:
                            FigureCmd::Insert {
                                align,
                                name,
                                no_keep_with_caption,
                                caption_style,
                                caption_bold,
                                caption_italic,
                                caption_align,
                                ..
                            },
                    } => {
                        assert_eq!(align.as_deref(), Some("left"));
                        assert_eq!(name.as_deref(), Some("plot"));
                        assert!(no_keep_with_caption);
                        assert_eq!(caption_style.as_deref(), Some("Caption"));
                        assert_eq!(caption_bold, Some(true));
                        assert_eq!(caption_italic, Some(false));
                        assert_eq!(caption_align.as_deref(), Some("center"));
                    }
                    _ => panic!("expected FigureCmd::Insert"),
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn cli_parses_preserve_vert_align_and_no_backup_flags() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let default_cli = Cli::try_parse_from([
                    "wordx",
                    "edit",
                    "replace-text",
                    "paper.docx",
                    "--para",
                    "p0",
                    "--old",
                    "300 W m−2",
                    "--new",
                    "350 W m−2",
                    "--plain",
                ])
                .unwrap();
                match default_cli.command {
                    Commands::Edit {
                        action:
                            EditCmd::ReplaceText {
                                plain,
                                preserve_vert_align,
                                ..
                            },
                    } => {
                        assert!(plain);
                        assert!(!preserve_vert_align);
                    }
                    _ => panic!("expected EditCmd::ReplaceText"),
                }

                let pres_cli = Cli::try_parse_from([
                    "wordx",
                    "edit",
                    "replace-text",
                    "paper.docx",
                    "--para",
                    "p0",
                    "--old",
                    "300 W m−2",
                    "--new",
                    "350 W m−2",
                    "--plain",
                    "--preserve-vert-align",
                ])
                .unwrap();
                assert!(!pres_cli.no_backup);
                match pres_cli.command {
                    Commands::Edit {
                        action:
                            EditCmd::ReplaceText {
                                plain,
                                preserve_vert_align,
                                ..
                            },
                    } => {
                        assert!(plain);
                        assert!(preserve_vert_align);
                    }
                    _ => panic!("expected EditCmd::ReplaceText"),
                }

                // --no-backup on edit replace-text & format bib-style, and tw units on format para
                let rep_nobak = Cli::try_parse_from([
                    "wordx",
                    "edit",
                    "replace-text",
                    "paper.docx",
                    "--para",
                    "p0",
                    "--old",
                    "a",
                    "--new",
                    "b",
                    "--no-backup",
                ])
                .unwrap();
                assert!(rep_nobak.no_backup);
                assert!(matches!(
                    rep_nobak.command,
                    Commands::Edit {
                        action: EditCmd::ReplaceText { .. },
                    }
                ));

                let bib_nobak = Cli::try_parse_from([
                    "wordx",
                    "format",
                    "bib-style",
                    "paper.docx",
                    "--no-backup",
                ])
                .unwrap();
                assert!(bib_nobak.no_backup);
                assert!(matches!(
                    bib_nobak.command,
                    Commands::Format {
                        action: FormatCmd::BibStyle { .. },
                    }
                ));

                let para_tw = Cli::try_parse_from([
                    "wordx",
                    "format",
                    "para",
                    "paper.docx",
                    "--all",
                    "--space-before",
                    "160tw",
                    "--space-after",
                    "240tw",
                ])
                .unwrap();
                match para_tw.command {
                    Commands::Format {
                        action:
                            FormatCmd::Para {
                                space_before,
                                space_after,
                                ..
                            },
                    } => {
                        assert_eq!(space_before.as_deref(), Some("160tw"));
                        assert_eq!(space_after.as_deref(), Some("240tw"));
                    }
                    _ => panic!("expected FormatCmd::Para"),
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn cli_parses_even_odd_gutter_and_mirror_margins_flags() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let page_cli = Cli::try_parse_from([
                    "wordx",
                    "format",
                    "page",
                    "paper.docx",
                    "--gutter",
                    "284tw",
                    "--mirror-margins",
                    "true",
                    "--even-odd",
                    "false",
                ])
                .unwrap();
                match page_cli.command {
                    Commands::Format {
                        action:
                            FormatCmd::Page {
                                gutter,
                                mirror_margins,
                                even_odd,
                                ..
                            },
                    } => {
                        assert_eq!(gutter.as_deref(), Some("284tw"));
                        assert_eq!(mirror_margins, Some(true));
                        assert_eq!(even_odd, Some(false));
                    }
                    _ => panic!("expected FormatCmd::Page"),
                }

                let pnum_cli = Cli::try_parse_from([
                    "wordx",
                    "format",
                    "page-num",
                    "paper.docx",
                    "--section",
                    "1",
                    "--even-odd",
                    "true",
                ])
                .unwrap();
                match pnum_cli.command {
                    Commands::Format {
                        action:
                            FormatCmd::PageNum {
                                section, even_odd, ..
                            },
                    } => {
                        assert_eq!(section, 1);
                        assert_eq!(even_odd, Some(true));
                    }
                    _ => panic!("expected FormatCmd::PageNum"),
                }

                let ftr_cli = Cli::try_parse_from([
                    "wordx",
                    "footer",
                    "set",
                    "paper.docx",
                    "--kind",
                    "default",
                    "--even-odd",
                    "false",
                ])
                .unwrap();
                match ftr_cli.command {
                    Commands::Footer {
                        action: HeaderFooterCmd::Set { even_odd, .. },
                    } => assert_eq!(even_odd, Some(false)),
                    _ => panic!("expected Commands::Footer"),
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn cli_parses_global_no_backup_across_subcommands() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                use clap::CommandFactory;

                Cli::command().debug_assert();

                let default_cli = Cli::try_parse_from([
                    "wordx",
                    "edit",
                    "delete-para",
                    "paper.docx",
                    "--para",
                    "p1",
                ])
                .unwrap();
                assert!(!default_cli.no_backup);

                let cases: &[&[&str]] = &[
                    &[
                        "wordx",
                        "edit",
                        "delete-para",
                        "paper.docx",
                        "--para",
                        "p1",
                        "--no-backup",
                    ],
                    &[
                        "wordx",
                        "--no-backup",
                        "edit",
                        "delete-para",
                        "paper.docx",
                        "--para",
                        "p1",
                    ],
                    &[
                        "wordx",
                        "edit",
                        "insert-after",
                        "paper.docx",
                        "--para",
                        "p0",
                        "--text",
                        "After",
                        "--no-backup",
                    ],
                    &[
                        "wordx",
                        "--no-backup",
                        "edit",
                        "insert-before",
                        "paper.docx",
                        "--para",
                        "p0",
                        "--text",
                        "Before",
                    ],
                    &[
                        "wordx",
                        "batch",
                        "paper.docx",
                        "--script",
                        "ops.json",
                        "--no-backup",
                    ],
                    &[
                        "wordx",
                        "--no-backup",
                        "batch",
                        "paper.docx",
                        "--script",
                        "ops.json",
                    ],
                    &[
                        "wordx",
                        "link",
                        "update",
                        "paper.docx",
                        "--old-url",
                        "https://a.test",
                        "--new-url",
                        "https://b.test",
                        "--no-backup",
                    ],
                    &[
                        "wordx",
                        "format",
                        "para",
                        "paper.docx",
                        "--all",
                        "--space-after",
                        "120tw",
                        "--no-backup",
                    ],
                    &[
                        "wordx",
                        "table",
                        "merge",
                        "paper.docx",
                        "--table",
                        "0",
                        "--r1",
                        "0",
                        "--c1",
                        "0",
                        "--r2",
                        "0",
                        "--c2",
                        "1",
                        "--no-backup",
                    ],
                    &[
                        "wordx",
                        "figure",
                        "insert",
                        "paper.docx",
                        "--image",
                        "fig.png",
                        "--no-backup",
                    ],
                    &[
                        "wordx",
                        "review",
                        "accept",
                        "paper.docx",
                        "--id",
                        "r1",
                        "--no-backup",
                    ],
                    &[
                        "wordx",
                        "cite",
                        "edit",
                        "paper.docx",
                        "--field",
                        "0",
                        "--remove-keys",
                        "KEY1",
                        "--no-backup",
                    ],
                    &[
                        "wordx",
                        "header",
                        "set",
                        "paper.docx",
                        "--kind",
                        "default",
                        "--text",
                        "Header",
                        "--no-backup",
                    ],
                ];

                for argv in cases {
                    let parsed = Cli::try_parse_from(*argv)
                        .unwrap_or_else(|e| panic!("failed parsing {argv:?}: {e}"));
                    assert!(parsed.no_backup, "expected no_backup=true for {argv:?}");
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn cli_parses_figure_and_table_xref_subcommands() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                for sub in ["figure", "table"] {
                    let sync = Cli::try_parse_from([
                        "wordx",
                        sub,
                        "sync",
                        "paper.docx",
                        "--numbering",
                        "chapter",
                        "--chapter",
                        "2",
                        "--label",
                        "Fig.,图",
                        "--cross-docs",
                        "a.docx",
                        "b.docx",
                        "-o",
                        "out.docx",
                        "--track",
                        "--author",
                        "Rev",
                        "--dry-run",
                        "--word-sync",
                        "--if-match",
                        "abc",
                        "--json",
                    ])
                    .unwrap();
                    let args = match sync.command {
                        Commands::Figure {
                            action: FigureCmd::Sync { args },
                        }
                        | Commands::Table {
                            action: TableCmd::Sync { args },
                        } => args,
                        _ => panic!("expected {sub} sync"),
                    };
                    assert_eq!(args.file, PathBuf::from("paper.docx"));
                    assert_eq!(args.scope, "main");
                    assert_eq!(args.numbering.as_deref(), Some("chapter"));
                    assert_eq!(args.chapter.as_deref(), Some("2"));
                    assert_eq!(args.label.as_deref(), Some("Fig.,图"));
                    assert_eq!(
                        args.cross_docs,
                        vec![PathBuf::from("a.docx"), PathBuf::from("b.docx")]
                    );
                    assert_eq!(args.commit.output, Some(PathBuf::from("out.docx")));
                    assert!(
                        args.track_args.track
                            && args.commit.dry_run
                            && args.commit.word_sync
                            && args.json
                    );
                    assert_eq!(args.track_args.author.as_deref(), Some("Rev"));
                    assert_eq!(args.commit.if_match.as_deref(), Some("abc"));

                    let reorder = Cli::try_parse_from([
                        "wordx",
                        sub,
                        "reorder",
                        "paper.docx",
                        "--scope",
                        "supplementary",
                        "--order",
                        "2,1",
                        "--delete",
                        "3",
                        "--cross-docs",
                        "s.docx",
                        "-o",
                        "r.docx",
                    ])
                    .unwrap();
                    let rargs = match reorder.command {
                        Commands::Figure {
                            action: FigureCmd::Reorder { args },
                        }
                        | Commands::Table {
                            action: TableCmd::Reorder { args },
                        } => args,
                        _ => panic!("expected {sub} reorder"),
                    };
                    assert_eq!(rargs.sync.scope, "supplementary");
                    assert_eq!(rargs.order.as_deref(), Some("2,1"));
                    assert_eq!(rargs.delete.as_deref(), Some("3"));
                    assert_eq!(rargs.sync.cross_docs, vec![PathBuf::from("s.docx")]);
                    assert_eq!(rargs.sync.commit.output, Some(PathBuf::from("r.docx")));

                    let link = Cli::try_parse_from([
                        "wordx",
                        sub,
                        "link",
                        "paper.docx",
                        "--numbering",
                        "flat",
                        "--label",
                        "Lbl",
                        "-o",
                        "l.docx",
                        "--dry-run",
                        "--json",
                    ])
                    .unwrap();
                    let largs = match link.command {
                        Commands::Figure {
                            action: FigureCmd::Link { args },
                        }
                        | Commands::Table {
                            action: TableCmd::Link { args },
                        } => args,
                        _ => panic!("expected {sub} link"),
                    };
                    assert_eq!(largs.scope, "main");
                    assert_eq!(largs.numbering.as_deref(), Some("flat"));
                    assert_eq!(largs.label.as_deref(), Some("Lbl"));
                    assert_eq!(largs.commit.output, Some(PathBuf::from("l.docx")));
                    assert!(largs.commit.dry_run && largs.json);
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn help_groups_cover_every_command_exactly_once() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let cmd = Cli::command();
                let mut registered: std::collections::HashSet<&str> =
                    std::collections::HashSet::new();
                for group in help::HELP_GROUPS {
                    for &name in group.commands {
                        assert!(
                            registered.insert(name),
                            "command `{name}` is duplicated across help::HELP_GROUPS"
                        );
                    }
                }

                let actual: std::collections::HashSet<String> = cmd
                    .get_subcommands()
                    .map(|sub| sub.get_name().to_string())
                    .filter(|name| name != "help")
                    .collect();

                let missing: Vec<&String> = actual
                    .iter()
                    .filter(|name| !registered.contains(name.as_str()))
                    .collect();
                assert!(
                    missing.is_empty(),
                    "Commands variants missing from help::HELP_GROUPS: {missing:?}"
                );

                let unknown: Vec<&&str> = registered
                    .iter()
                    .filter(|&&name| !actual.contains(name))
                    .collect();
                assert!(
                    unknown.is_empty(),
                    "Unknown command names in help::HELP_GROUPS: {unknown:?}"
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn root_help_is_grouped_scannable_and_free_of_ooxml_jargon() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let cmd = Cli::command();
                let rendered = help::render_grouped_root_help(&cmd);

                for group in help::HELP_GROUPS {
                    let heading_line = format!("{}:", group.heading);
                    assert!(
                        rendered.contains(&heading_line),
                        "missing workflow heading `{heading_line}` in root help:\n{rendered}"
                    );
                    for &name in group.commands {
                        assert!(
                            rendered.contains(&format!("  {name}")),
                            "missing command `{name}` in root help:\n{rendered}"
                        );
                    }
                }

                let forbidden_jargon = [
                    "<w:",
                    "<m:",
                    "<wps:",
                    "<v:",
                    "<wp:",
                    "<mc:",
                    "mc:Ignorable",
                    "w:tblGrid",
                    "w:tcW",
                    "tblHeader",
                    "cantSplit",
                    "tblCellMar",
                    "core.xml",
                    "app.xml",
                    "custom.xml",
                    "numbering.xml",
                    "styles.xml",
                    "chart*.xml",
                    "twips",
                ];
                for token in forbidden_jargon {
                    assert!(
                        !rendered.contains(token),
                        "root help exposed raw OOXML jargon `{token}`:\n{rendered}"
                    );
                }

                for line in rendered.lines() {
                    assert!(
                        line.chars().count() <= 80,
                        "root help line exceeds 80 columns ({} chars): `{line}`",
                        line.chars().count()
                    );
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn subcommand_short_help_is_plain_and_long_help_keeps_ooxml_details() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let mut root = Cli::command();

                let checked_root_subs: &[(&str, &[&str], &[&str])] = &[
                    ("new", &["docProps/core.xml", "dc:title"], &["docProps/core.xml", "dc:title"]),
                    ("stats", &["<w:tbl>", "docProps/app.xml"], &["<w:tbl>", "docProps/app.xml"]),
                    ("sdt", &["<w:sdt>", "<w:sdtPr>"], &["<w:sdt>", "<w:sdtPr>"]),
                    ("textbox", &["<wps:txbx>", "<v:textbox>"], &["<wps:txbx>", "<v:textbox>"]),
                    ("bookmark", &["<w:bookmarkStart>", "<w:bookmarkEnd>"], &["<w:bookmarkStart>", "<w:bookmarkEnd>"]),
                    ("meta", &["core.xml", "app.xml", "custom.xml"], &["docProps/core.xml", "docProps/app.xml", "docProps/custom.xml"]),
                ];

                for &(sub_name, forbidden_in_short, required_in_long) in checked_root_subs {
                    let sub = root.find_subcommand_mut(sub_name).unwrap();
                    let short_help = sub.render_help().to_string();
                    let long_help = sub.render_long_help().to_string();

                    for &token in forbidden_in_short {
                        assert!(
                            !short_help.contains(token),
                            "short help for `{sub_name}` exposed `{token}`:\n{short_help}"
                        );
                    }
                    for &token in required_in_long {
                        assert!(
                            long_help.contains(token),
                            "long help for `{sub_name}` lost technical detail `{token}`:\n{long_help}"
                        );
                    }
                }

                let table = root.find_subcommand_mut("table").unwrap();
                let widths = table.find_subcommand_mut("widths").unwrap();
                let widths_short = widths.render_help().to_string();
                let widths_long = widths.render_long_help().to_string();
                for token in ["twips", "w:tblGrid", "w:tcW"] {
                    assert!(
                        !widths_short.contains(token),
                        "short help for `table widths` exposed `{token}`:\n{widths_short}"
                    );
                    assert!(
                        widths_long.contains(token),
                        "long help for `table widths` lost `{token}`:\n{widths_long}"
                    );
                }

                let props = table.find_subcommand_mut("props").unwrap();
                let props_short = props.render_help().to_string();
                let props_long = props.render_long_help().to_string();
                for token in ["twips", "tblCellMar", "<w:tcFitText/>", "<w:tblHeader/>", "<w:cantSplit/>"] {
                    assert!(
                        !props_short.contains(token),
                        "short help for `table props` exposed `{token}`:\n{props_short}"
                    );
                    assert!(
                        props_long.contains(token),
                        "long help for `table props` lost `{token}`:\n{props_long}"
                    );
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn completions_include_unified_sync_and_existing_commands() {
        for shell in [Shell::Bash, Shell::Zsh, Shell::Fish, Shell::PowerShell] {
            let bytes = render_completions(shell);
            let script = String::from_utf8(bytes).unwrap();
            for name in [
                "sync",
                "sync-fields",
                "sync-frontmatter",
                "format",
                "style",
                "table",
                "figure",
                "xref",
                "eq",
                "mcp",
            ] {
                assert!(
                    script.contains(name),
                    "missing `{name}` in {shell:?} completions"
                );
            }
        }
    }

    #[test]
    fn unified_sync_frontmatter_parses_output_dir_and_word_sync_flags() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let cli = Cli::try_parse_from([
                    "wordx",
                    "sync",
                    "frontmatter",
                    "master.docx",
                    "ch1.docx",
                    "ch2.docx",
                    "--word-sync",
                    "--output-dir",
                    "synced_out",
                ])
                .unwrap();
                match cli.command {
                    Commands::Sync {
                        action: SyncCmd::Frontmatter(args),
                    } => {
                        assert_eq!(args.source, PathBuf::from("master.docx"));
                        assert_eq!(
                            args.targets,
                            vec![PathBuf::from("ch1.docx"), PathBuf::from("ch2.docx")]
                        );
                        assert!(args.word_sync);
                        assert_eq!(args.output_dir, Some(PathBuf::from("synced_out")));
                    }
                    _ => panic!("expected Commands::Sync(SyncCmd::Frontmatter)"),
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
