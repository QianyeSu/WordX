mod batch;
mod cite_cmds;
mod commands;
mod config;
mod doc_cmds;
mod edit_cmds;
mod figure_cmds;
mod format_cmds;
mod mcp;
mod output;
mod review_cmds;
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
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::{Shell, generate};
use commands::{
    CommitOptions, EXIT_OK, EXIT_RUNTIME_ERROR, FailOn, ReadFormat, ReadSliceOptions, ReadView,
    classify_error_exit_code, cmd_check_dir, cmd_cite_list, cmd_cite_unlink_with_opts,
    cmd_comments_list, cmd_doctor, cmd_inspect, cmd_lint_with_scope,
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
    cmd_edit_insert, cmd_edit_replace, cmd_edit_split_para, cmd_review_accept_all,
    cmd_review_accept_all_with_part, cmd_review_stats, cmd_search_with_scope, cmd_table_append_row,
    cmd_table_checkbox, cmd_table_list, cmd_table_read, cmd_table_set_cell,
};
use figure_cmds::{
    cmd_figure_audit_with_opts, cmd_figure_insert_with_opts, cmd_figure_link, cmd_figure_list,
    cmd_figure_props, cmd_figure_renumber, cmd_figure_reorder, cmd_figure_replace, cmd_figure_sync,
    cmd_xref_list, cmd_xref_sync,
};
use format_cmds::{
    FormatBibStyleOptions, FormatTocOptions, cmd_format_bib_style, cmd_format_break,
    cmd_format_clean_outline, cmd_format_clear_with_scope, cmd_format_compat, cmd_format_fonts,
    cmd_format_fonts_clean, cmd_format_inspect_with_scope, cmd_format_landscape,
    cmd_format_math_with_scope, cmd_format_page, cmd_format_page_border, cmd_format_page_break,
    cmd_format_page_num, cmd_format_para_with_scope, cmd_format_preset, cmd_format_sections,
    cmd_format_style_set_with_opts, cmd_format_styles, cmd_format_text_with_scope,
    cmd_format_toc_styles, cmd_format_toc_with_opts, cmd_format_watermark, cmd_header_footer_list,
    cmd_header_footer_set, cmd_header_footer_unlink,
};
use review_cmds::{
    cmd_comments_export, cmd_comments_resolve, cmd_diff, cmd_review_accept,
    cmd_review_accept_with_part, cmd_review_export_clean, cmd_review_list_with_scope,
    cmd_review_merge_feedback, cmd_review_reject, cmd_review_reject_all,
    cmd_review_reject_with_part, cmd_review_summary, cmd_review_summary_with_part,
};
use table_cmds::{
    cmd_eq_link, cmd_eq_sync, cmd_table_convert_to_text, cmd_table_delete_row_tracked,
    cmd_table_export, cmd_table_from_csv, cmd_table_insert_row, cmd_table_link, cmd_table_merge,
    cmd_table_props, cmd_table_reorder, cmd_table_set_formula, cmd_table_split, cmd_table_style,
    cmd_table_sync, cmd_table_widths,
};
use wordx_cite::{CitationAuditOptions, ZoteroSearchFilter};
use wordx_review::{HeaderFooterSlot, ScopeQuery, StatsFilterOptions};

use crate::batch::cmd_batch;
use crate::commands::ProfileArg;

#[derive(Parser)]
#[command(
    name = "wordx",
    version,
    about = "Surgical, zero-dependency Rust CLI for Word (.docx) manuscripts, Zotero/EndNote citations, and OMML math"
)]
struct Cli {
    /// Print unified paragraph/XML diff preview on stdout (or stderr with --json) before committing or during --dry-run
    #[arg(long, global = true)]
    diff: bool,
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

/// Shared write-commit flags (`-o/--output`, `--dry-run`, `--no-backup`, `--word-sync`, `--if-match`;
/// `--diff` is accepted globally across all subcommands).
#[derive(Debug, Clone, Default, Args)]
struct CommitArgs {
    /// Write modified .docx to a separate output path instead of overwriting the input file
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Simulate edits and emit the report without writing any changes to disk
    #[arg(long)]
    dry_run: bool,
    /// Disable creating/updating the single rolling *.backup_session.docx backup for this write
    #[arg(long)]
    no_backup: bool,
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
    /// Emit Word Track Changes (<w:ins> / <w:del> / <w:pPrChange>) instead of silent edits
    #[arg(long)]
    track: bool,
    /// Author name recorded on Track Changes elements (defaults to configured wordx author)
    #[arg(long)]
    author: Option<String>,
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

#[derive(Subcommand)]
enum Commands {
    /// Create a new minimal valid .docx file from embedded OOXML presets, a .dotx template, or Markdown (--from-md)
    New {
        file: PathBuf,
        #[arg(long, default_value = "blank")]
        preset: String,
        #[arg(long)]
        from_dotx: Option<PathBuf>,
        #[arg(long)]
        from_md: Option<PathBuf>,
        #[arg(long)]
        clear_body: bool,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        author: Option<String>,
        #[arg(long, default_value = "a4")]
        paper: String,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        json: bool,
    },
    /// Inspect package structure, namespaces, citations, math, and revision stats
    Inspect {
        file: PathBuf,
        #[arg(long)]
        fast: bool,
        #[arg(long)]
        json: bool,
    },
    /// Inspect heading hierarchy, section spans, and per-section table/figure counts
    Outline {
        file: PathBuf,
        #[arg(long)]
        part: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Compute EN/CJK word counts, reading time, structural totals, and per-section breakdowns
    Stats {
        file: PathBuf,
        #[arg(long, default_value = "final")]
        view: String,
        #[arg(long)]
        by_section: bool,
        #[arg(long)]
        exclude_tables: bool,
        #[arg(long)]
        include_footnotes: bool,
        #[arg(long)]
        section: Option<String>,
        #[arg(long)]
        body_only: bool,
        #[arg(long)]
        exclude_refs: bool,
        #[arg(long)]
        exclude_captions: bool,
        #[arg(long, value_delimiter = ',')]
        exclude_sections: Vec<String>,
        #[arg(long)]
        sync_app_xml: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Read paragraphs with compact folded math and citation markers
    Read {
        /// Path to .docx file
        file: PathBuf,
        #[command(flatten)]
        scope: ScopeFilterArgs,
        /// Inclusive paragraph index range (`p0..p10` or `p0-p10`)
        #[arg(long)]
        range: Option<String>,
        /// Target OOXML part (`body`, `header1`, `footer1`, `footnotes`, `endnotes`, or `word/...`)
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
    /// Search paragraphs by text or regex with compact output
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
    /// Validate XML well-formedness, mc:Ignorable namespaces, and citation JSON/XML integrity
    Validate {
        file: PathBuf,
        #[arg(long)]
        strict: bool,
        #[arg(long)]
        json: bool,
    },
    /// Run academic and OOXML hygiene checks (spacing, dashes, p-values, math slashes)
    Lint {
        /// Path to .docx file
        file: PathBuf,
        /// Rule profile (`academic`, `chinese-thesis`, or `general`)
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
    /// Validate and lint a directory or glob of .docx files sequentially with bounded O(single-doc) memory
    CheckDir {
        /// Directory path or glob pattern (e.g. papers or papers/**/*.docx)
        target: String,
        #[arg(long, value_enum)]
        profile: Option<ProfileArg>,
        #[arg(long, value_enum, default_value_t = FailOn::Error)]
        fail_on: FailOn,
        #[arg(short, long)]
        recursive: bool,
        #[arg(long)]
        strict: bool,
        #[arg(long)]
        json: bool,
    },
    /// Surgical paragraph editing (replace-text, insert-after, insert-before, delete-para)
    Edit {
        #[command(subcommand)]
        action: EditCmd,
    },
    /// Inspect and surgically update fonts, sizes, colors, spacing, margins, and journal presets
    Format {
        #[command(subcommand)]
        action: FormatCmd,
    },
    /// Read and edit Word tables and checkboxes (preserving borders, widths, and styles)
    Table {
        #[command(subcommand)]
        action: TableCmd,
    },
    /// Execute a transactional JSON batch of surgical edits, table updates, and review actions
    #[command(after_help = concat!(
        "Example script.json (atomic single-write execution; prefer over shell `for` loops to save SSD writes):\n",
        "  {\"ops\":[",
        "{\"op\":\"replace_text\",\"para\":\"p0\",\"old\":\"draft\",\"new\":\"final\"},",
        "{\"op\":\"format_para\",\"range\":\"p1-p5\",\"space_before\":\"0pt\",\"space_after\":\"6pt\"}",
        "]}"
    ))]
    Batch {
        file: PathBuf,
        #[arg(long)]
        script: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        track: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Track Changes statistics and dry-run/live accept-all with orphan math diagnostics
    Review {
        #[command(subcommand)]
        action: ReviewCmd,
    },
    /// Inspect or strip reviewer comments
    Comments {
        #[command(subcommand)]
        action: CommentsCmd,
    },
    /// Inspect, validate, or unlink citation fields (Zotero, EndNote, Mendeley, NoteExpress)
    Cite {
        #[command(subcommand)]
        action: CiteCmd,
    },
    /// Compile LaTeX-subset math into Word-native <m:oMath> XML
    Math {
        #[command(subcommand)]
        action: MathCmd,
    },
    /// Query live Microsoft Word for exact rendered page and line number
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
    /// DrawingML figure inspection, replacement, insertion, and auto cross-ref management
    Figure {
        #[command(subcommand)]
        action: FigureCmd,
    },
    /// List or synchronize native Word SEQ/REF cross-reference fields
    Xref {
        #[command(subcommand)]
        action: XrefCmd,
    },
    /// Auto-sync and link equation cross-references (<m:eqArr> #(n) and Eq. (N))
    Eq {
        #[command(subcommand)]
        action: EqCmd,
    },
    /// Generate word-level Track Changes redline diff between two .docx manuscripts
    Diff {
        old: PathBuf,
        new: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Concatenate multiple .docx documents onto a base .docx with ID, style, and media remapping
    Merge {
        base: PathBuf,
        #[arg(required = true, num_args = 1..)]
        parts: Vec<PathBuf>,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long = "break", default_value = "page")]
        break_kind: String,
        #[arg(long)]
        preserve_styles: bool,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Split a .docx manuscript by heading level, section break, or paragraph range into valid standalone .docx files
    Split {
        file: PathBuf,
        #[arg(long)]
        out_dir: PathBuf,
        #[arg(long)]
        by: Option<String>,
        #[arg(long)]
        ranges: Option<String>,
        #[arg(long)]
        prefix: Option<String>,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Restore a .docx file from its single rolling *.backup_session.docx backup
    #[command(visible_alias = "restore-backup")]
    Undo {
        file: PathBuf,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        json: bool,
    },
    /// List, add, or delete footnotes and endnotes
    Footnote {
        #[command(subcommand)]
        action: FootnoteCmd,
    },
    /// Inspect or strip identifying metadata, anonymize authors, strip rsid attributes, prune media, or fix docPr IDs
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
    /// List, add, or validate external hyperlinks
    Link {
        #[command(subcommand)]
        action: LinkCmd,
    },
    /// Export .docx to PDF or rasterized PNG page images
    Export {
        #[command(subcommand)]
        action: ExportCmd,
    },
    /// Inspect or insert native Word numbering.xml bulleted/decimal/outline lists
    List {
        #[command(subcommand)]
        action: ListCmd,
    },
    /// Inspect, create/edit, or unlink per-section headers (default/first/even)
    Header {
        #[command(subcommand)]
        action: HeaderFooterCmd,
    },
    /// Inspect, create/edit, or unlink per-section footers (default/first/even)
    Footer {
        #[command(subcommand)]
        action: HeaderFooterCmd,
    },
    /// Inspect and update Content Controls (<w:sdt>) while preserving <w:sdtPr> metadata
    Sdt {
        #[command(subcommand)]
        action: SdtCmd,
    },
    /// List, read, and update textboxes (<wps:txbx> / <v:textbox>) keeping mc:Choice and mc:Fallback synchronized
    Textbox {
        #[command(subcommand)]
        action: TextboxCmd,
    },
    /// List, add, or delete Word bookmarks (<w:bookmarkStart> / <w:bookmarkEnd>)
    Bookmark {
        #[command(subcommand)]
        action: BookmarkCmd,
    },
    /// Inspect or fill {{key}} template placeholders across body, tables, headers, footers, and notes
    Template {
        #[command(subcommand)]
        action: TemplateCmd,
    },
    /// Read or update core.xml, app.xml, and non-Zotero custom.xml document metadata
    Meta {
        #[command(subcommand)]
        action: MetaCmd,
    },
    /// Import style definitions (and optional theme) from a reference .docx
    Style {
        #[command(subcommand)]
        action: StyleCmd,
    },
    /// List, inspect, and update native DrawingML charts (chart*.xml) and embedded .xlsx sheets
    Chart {
        #[command(subcommand)]
        action: ChartCmd,
    },
    /// Sync TOC/TOF/LOT, SEQ/REF/PAGEREF & offline Zotero previews (quiet-open by default), and optionally probe Zotero/Word
    SyncFields {
        file: PathBuf,
        #[arg(long)]
        offline_cite_preview: bool,
        #[arg(long)]
        cite_style: Option<String>,
        #[arg(long)]
        word_refresh: bool,
        #[arg(long)]
        zotero_refresh: bool,
        #[arg(long)]
        zotero_port: Option<u16>,
        #[arg(long)]
        update_fields_on_open: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Sync leading front-matter (title, authors+superscripts, affiliations, corresponding author) from a source .docx into sibling target .docx files
    SyncFrontmatter {
        source: PathBuf,
        #[arg(required = true)]
        targets: Vec<PathBuf>,
        #[arg(long)]
        paragraphs: Option<usize>,
        #[arg(long)]
        check_only: bool,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Diagnose local wordx environment (Zotero SQLite, Better BibTeX RPC, Word/LibreOffice, temp/RAM disk)
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Generate shell completion script for bash, zsh, fish, or powershell
    Completions {
        #[arg(value_enum)]
        shell: CompletionShell,
    },
    /// Start sandboxed Model Context Protocol (MCP) server over stdio
    Mcp {
        #[arg(long = "allow-dir")]
        allow_dirs: Vec<PathBuf>,
        #[arg(long)]
        read_only: bool,
        #[arg(long = "toolset", value_delimiter = ',')]
        toolsets: Vec<String>,
        #[arg(long)]
        untrusted_fence: bool,
        #[arg(long)]
        no_overwrite: bool,
    },
}

#[derive(Subcommand)]
enum EditCmd {
    /// Surgically replace text inside a paragraph, including across `<m:oMath>` and citation field barriers via visible-text anchors or `{{MATH}}`/`{{FIELD}}`/`{{BARRIER}}` placeholders (keeps math & fields untouched)
    ReplaceText {
        file: PathBuf,
        #[arg(long)]
        part: Option<String>,
        #[arg(long)]
        para: Option<String>,
        #[arg(long)]
        anchor: Option<String>,
        #[arg(long)]
        old: String,
        #[arg(long)]
        new: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        plain: bool,
        #[arg(long)]
        track: bool,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        word_diff: bool,
        #[arg(long)]
        include_sdt: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Insert a new styled paragraph after the anchor paragraph
    InsertAfter {
        file: PathBuf,
        #[arg(long)]
        para: Option<String>,
        #[arg(long)]
        anchor: Option<String>,
        #[arg(long)]
        text: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        plain: bool,
        #[arg(long)]
        track: bool,
        /// Preserve cloned heading layout properties (<w:keepNext/> and <w:outlineLvl>) from the anchor paragraph
        #[arg(long)]
        preserve_heading_props: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Insert a new styled paragraph before the anchor paragraph
    InsertBefore {
        file: PathBuf,
        #[arg(long)]
        para: Option<String>,
        #[arg(long)]
        anchor: Option<String>,
        #[arg(long)]
        text: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        plain: bool,
        #[arg(long)]
        track: bool,
        /// Preserve cloned heading layout properties (<w:keepNext/> and <w:outlineLvl>) from the anchor paragraph
        #[arg(long)]
        preserve_heading_props: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Delete a paragraph (or mark as <w:del> when --track is set)
    DeletePara {
        file: PathBuf,
        #[arg(long)]
        para: Option<String>,
        #[arg(long)]
        anchor: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        track: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        allow_citation_delete: bool,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Parse Markdown (headings, lists, tables, $...$/$$...$$ math) and append OOXML blocks via PatchSet
    AppendMd {
        file: PathBuf,
        #[arg(long)]
        md: Option<String>,
        #[arg(long)]
        md_file: Option<PathBuf>,
        #[arg(long)]
        after: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        track: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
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
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Read a table's cells in Markdown or JSON
    Read {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        table: usize,
        #[arg(long, value_enum, default_value_t = ReadFormat::Md)]
        format: ReadFormat,
    },
    /// Update a cell's content while preserving borders, widths, and styles
    SetCell {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        table: usize,
        #[arg(long)]
        row: usize,
        #[arg(long)]
        col: usize,
        #[arg(long)]
        text: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        markup: bool,
        #[arg(long)]
        track: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
    },
    /// Append a new row cloning the last row's exact styling
    AppendRow {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        table: usize,
        #[arg(long)]
        cells: String,
        #[arg(long, default_value = "|")]
        delimiter: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        markup: bool,
        #[arg(long)]
        track: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
    },
    /// Toggle a Unicode checkbox (□/☑) by label
    Checkbox {
        file: PathBuf,
        #[arg(long)]
        label: String,
        #[arg(long, action = clap::ArgAction::Set)]
        checked: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        track: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
    },
    /// Auto-sync table numbers 1..N (or chapter-numbered e.g. 表1-2) across captions and prose mentions
    Sync {
        file: PathBuf,
        #[arg(long, default_value = "main")]
        scope: String,
        #[arg(long)]
        numbering: Option<String>,
        #[arg(long)]
        chapter: Option<String>,
        #[arg(long)]
        label: Option<String>,
        #[arg(long = "cross-docs", num_args = 1..)]
        cross_docs: Vec<PathBuf>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        track: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Physically delete/reorder table+caption blocks (e.g. --delete 1-2 or --delete 4) and auto-sync all cross-references
    Reorder {
        file: PathBuf,
        #[arg(long, default_value = "main")]
        scope: String,
        #[arg(long)]
        order: Option<String>,
        #[arg(long)]
        delete: Option<String>,
        #[arg(long)]
        numbering: Option<String>,
        #[arg(long)]
        chapter: Option<String>,
        #[arg(long)]
        label: Option<String>,
        #[arg(long = "cross-docs", num_args = 1..)]
        cross_docs: Vec<PathBuf>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        track: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Upgrade plain-text table captions & prose mentions into native bookmarks + SEQ/REF fields
    Link {
        file: PathBuf,
        #[arg(long, default_value = "main")]
        scope: String,
        #[arg(long)]
        numbering: Option<String>,
        #[arg(long)]
        label: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Apply a table formatting preset (three-line, apa, ieee, grid)
    Style {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        table: usize,
        #[arg(long, default_value = "three-line")]
        preset: String,
        #[arg(long)]
        no_repeat_header: bool,
        #[arg(long)]
        allow_row_split: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Insert a new row before --before-row cloning exact border and cell styles
    InsertRow {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        table: usize,
        #[arg(long, alias = "row")]
        before_row: usize,
        #[arg(long)]
        cells: String,
        #[arg(long, default_value = "|")]
        delimiter: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        markup: bool,
        #[arg(long)]
        track: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Delete a table row by index
    DeleteRow {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        table: usize,
        #[arg(long)]
        row: usize,
        #[arg(long)]
        allow_citation_delete: bool,
        #[arg(long)]
        track: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Merge a rectangular range of cells (r1,c1)..(r2,c2) using gridSpan and vMerge
    Merge {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        table: usize,
        #[arg(long)]
        r1: usize,
        #[arg(long)]
        c1: usize,
        #[arg(long)]
        r2: usize,
        #[arg(long)]
        c2: usize,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Split a horizontally/vertically merged cell back into individual cells
    Split {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        table: usize,
        #[arg(long)]
        row: usize,
        #[arg(long)]
        col: usize,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Set custom column widths (twips or percentages) syncing w:tblGrid and w:tcW
    Widths {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        table: usize,
        #[arg(long)]
        widths: String,
        #[arg(long)]
        percent: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Set row/cell/table properties (tblHeader, cantSplit, shading, vAlign, hAlign, preset, tblCellMar)
    Props {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        table: usize,
        #[arg(long)]
        rows: Option<String>,
        #[arg(long)]
        cols: Option<String>,
        #[arg(long, action = clap::ArgAction::Set)]
        tbl_header: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set)]
        cant_split: Option<bool>,
        #[arg(long)]
        shading: Option<String>,
        #[arg(long)]
        v_align: Option<String>,
        #[arg(long)]
        h_align: Option<String>,
        #[arg(long)]
        preset: Option<String>,
        #[arg(long)]
        margin: Option<u32>,
        #[arg(long)]
        margin_top: Option<u32>,
        #[arg(long)]
        margin_bottom: Option<u32>,
        #[arg(long)]
        margin_left: Option<u32>,
        #[arg(long)]
        margin_right: Option<u32>,
        /// Enable or disable cell Fit Text (<w:tcFitText/>) on targeted cells
        #[arg(long, action = clap::ArgAction::Set)]
        fit_text: Option<bool>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Insert and evaluate a Word formula field (=SUM/AVERAGE/COUNT/MIN/MAX(...)) in a table cell
    SetFormula {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        table: usize,
        #[arg(long)]
        row: usize,
        #[arg(long)]
        col: usize,
        #[arg(long)]
        expr: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Export a table to RFC-4180 CSV, TSV, Markdown, or JSON (normalizing gridSpan/vMerge)
    Export {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        table: usize,
        #[arg(long)]
        format: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Create and insert a styled <w:tbl> from an RFC-4180 CSV or TSV file
    FromCsv {
        file: PathBuf,
        #[arg(long)]
        csv: PathBuf,
        #[arg(long)]
        after: Option<String>,
        #[arg(long)]
        preset: Option<String>,
        #[arg(long)]
        has_header: bool,
        #[arg(long)]
        delimiter: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Convert a table to body paragraphs in reading order
    ConvertToText {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        table: usize,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ReviewCmd {
    /// Summarize Track Changes and comments
    Stats {
        file: PathBuf,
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
        file: PathBuf,
        #[arg(long = "id", value_delimiter = ',')]
        ids: Vec<String>,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        part: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Selectively reject revisions by --id or --author (or --all)
    Reject {
        file: PathBuf,
        #[arg(long = "id", value_delimiter = ',')]
        ids: Vec<String>,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        part: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Accept all revisions (or simulate with --dry-run to catch orphan math and spacing bugs)
    AcceptAll {
        file: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        strip_comments: bool,
        #[arg(long)]
        part: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Reject all Track Changes revisions (restores deletions/snapshots, removes insertions/moves)
    RejectAll {
        file: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        part: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Summarize Track Changes revisions per author (counts, word deltas, paragraph hotspots)
    Summary {
        file: PathBuf,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        format: Option<String>,
        #[arg(long)]
        part: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 3-way merge non-conflicting co-author Track Changes and comments
    MergeFeedback {
        #[arg(long)]
        base: PathBuf,
        #[arg(long)]
        into: PathBuf,
        #[arg(long)]
        from: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        comments_only: bool,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Export a clean submission-ready .docx from a tracked manuscript without modifying the source
    ExportClean {
        file: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        strip_hidden: bool,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        strip_comments: bool,
        #[arg(long)]
        normalize_review_colors: bool,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum CommentsCmd {
    /// List comments from word/comments.xml (with paragraph index, anchored text, resolved & parentId)
    List {
        file: PathBuf,
        #[arg(long)]
        unresolved_only: bool,
        #[arg(long)]
        json: bool,
    },
    /// Add a comment (or reply) anchored to a paragraph, multi-paragraph range, or target substring
    Add {
        file: PathBuf,
        #[arg(long)]
        para: Option<String>,
        #[arg(long)]
        end_para: Option<String>,
        #[arg(long)]
        anchor: Option<String>,
        #[arg(long)]
        target_text: Option<String>,
        #[arg(long)]
        text: String,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        initials: Option<String>,
        #[arg(long)]
        reply_to: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Mark a comment resolved (or --reopen to mark unresolved) in commentsExtended.xml
    Resolve {
        file: PathBuf,
        #[arg(long)]
        id: String,
        #[arg(long)]
        reopen: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Selectively delete a comment by ID (optionally cascading to descendant replies)
    Delete {
        file: PathBuf,
        #[arg(long)]
        id: String,
        #[arg(long)]
        cascade: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Strip all comment anchors, references, and comments.xml parts cleanly
    Strip {
        file: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
    },
    /// Export threaded reviewer comments as Markdown, CSV, or JSON for Response-to-Reviewers workflows
    Export {
        file: PathBuf,
        #[arg(long)]
        format: Option<String>,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        include_resolved: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum CiteCmd {
    /// List detected citation fields in a .docx file, or filtered Zotero/bib library entries
    List {
        file: Option<PathBuf>,
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long)]
        bib: Option<PathBuf>,
        #[arg(long, alias = "group")]
        library: Option<String>,
        #[arg(long)]
        list_libraries: bool,
        #[arg(long)]
        collection: Option<String>,
        #[arg(long)]
        recursive: bool,
        #[arg(long = "tag", value_delimiter = ',')]
        tags: Vec<String>,
        #[arg(long = "type", value_delimiter = ',')]
        item_types: Vec<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Validate every citation payload (Zotero JSON escapes, EndNote XML, field balance)
    Validate {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Deep cross-part citation audit (duplicates, orphan fldChars, Track Changes, prefs, missing/stale/uncited, language & bibliography cross-check)
    Audit {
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
        #[arg(long)]
        json: bool,
    },
    /// Surgically repair broken Zotero RTF escapes, duplicate citationIDs, empty/desynced display runs, Track Changes hazards, and ZOTERO_PREF_* chunks
    Repair {
        file: PathBuf,
        #[arg(long)]
        unwrap_track_hazards: bool,
        #[arg(long)]
        harden_bib_style: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Convert dynamic citation/bibliography fields to static text for journal submission
    Unlink {
        file: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long, default_value = "all")]
        kinds: String,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Inspect discovered Zotero SQLite database path and item counts (read-only)
    DbInfo {
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long)]
        list_libraries: bool,
        #[arg(long)]
        json: bool,
    },
    /// Search local Zotero SQLite, Better BibTeX JSON-RPC (--bbt), or external .bib/.ris/.json file (read-only)
    Search {
        #[arg(default_value = "")]
        query: String,
        #[arg(long, default_value_t = 10)]
        limit: usize,
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long)]
        bib: Option<PathBuf>,
        #[arg(long)]
        bbt: bool,
        #[arg(long)]
        bbt_url: Option<String>,
        #[arg(long, alias = "group")]
        library: Option<String>,
        #[arg(long)]
        list_libraries: bool,
        #[arg(long)]
        collection: Option<String>,
        #[arg(long)]
        recursive: bool,
        #[arg(long = "tag", value_delimiter = ',')]
        tags: Vec<String>,
        #[arg(long = "type", value_delimiter = ',')]
        item_types: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// Inject a live Zotero CSL field, yellow placeholder, or EndNote temporary citation
    Inject {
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
        #[arg(long)]
        para: Option<String>,
        #[arg(long)]
        anchor: Option<String>,
        #[arg(long)]
        after: Option<String>,
        #[arg(long, value_delimiter = ',')]
        keys: Vec<String>,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        display: Option<String>,
        #[arg(long)]
        locator: Option<String>,
        #[arg(long)]
        locator_label: Option<String>,
        #[arg(long)]
        prefix: Option<String>,
        #[arg(long)]
        suffix: Option<String>,
        #[arg(long)]
        suppress_author: bool,
        #[arg(long)]
        item_specs: Option<String>,
        #[arg(long)]
        mode: Option<String>,
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long)]
        bib: Option<PathBuf>,
        #[arg(long)]
        bbt: bool,
        #[arg(long)]
        bbt_url: Option<String>,
        #[arg(long, alias = "group")]
        library: Option<String>,
        #[arg(long)]
        style: Option<String>,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        superscript: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        track: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Pre-insert an offline ADDIN ZOTERO_BIBL field and mark hasBibliography="1"
    BibInit {
        file: PathBuf,
        #[arg(long)]
        after: Option<String>,
        #[arg(long)]
        style: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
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
        file: PathBuf,
        #[arg(long, default_value = "nature")]
        style_mode: String,
        /// Optional path to a .csl file or installed CSL style slug/alias to evaluate via CSL 1.0.2 engine
        #[arg(long)]
        csl: Option<String>,
        /// Optional Zotero styles directory used to resolve CSL slugs or dependent style parents
        #[arg(long)]
        styles_dir: Option<PathBuf>,
        #[arg(long)]
        with_bib: bool,
        #[arg(long)]
        bilingual: bool,
        /// Author surname casing in bibliography previews (`upper` or `title`)
        #[arg(long, default_value = "upper")]
        author_case: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Surgically sync embedded Zotero itemData fields from CSL-JSON and optionally detach stale live DB URIs
    SyncItemdata {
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
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Export embedded Zotero (itemData) and EndNote (`<record>`) references to .bib, .ris, or CSL-JSON
    ExportBib {
        file: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        format: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Convert temporary {Author, Year} or `[@key]` markers into live Zotero CSL fields
    UpgradeTemp {
        file: PathBuf,
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long)]
        bib: Option<PathBuf>,
        #[arg(long, alias = "group")]
        library: Option<String>,
        #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
        superscript: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Conservatively relink unlinked plain-text citations ((Author, Year) or `[1]`) to live Zotero CSL fields
    Relink {
        file: PathBuf,
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long)]
        bib: Option<PathBuf>,
        #[arg(long, alias = "group")]
        library: Option<String>,
        #[arg(long)]
        style: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Convert EndNote ADDIN EN.CITE fields into {Author, Year #RecNum} temporary markers
    UnformatEndnote {
        file: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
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
        #[arg(required = true)]
        files: Vec<PathBuf>,
        #[arg(long)]
        collection: Option<String>,
        #[arg(long = "tag", value_delimiter = ',')]
        tags: Vec<String>,
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long, alias = "group")]
        library: Option<String>,
        #[arg(long)]
        port: Option<u16>,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        skip_duplicates: bool,
        #[arg(long)]
        split_cjk_names: bool,
        #[arg(long)]
        auto_language: bool,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// One-shot journal citation style switch (ZOTERO_PREF_* + CSL check + offline preview + optional bib sync)
    SwitchStyle {
        file: PathBuf,
        #[arg(long)]
        style: String,
        #[arg(long)]
        locale: Option<String>,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        sync_preview: bool,
        #[arg(long)]
        with_bib: bool,
        #[arg(long)]
        init_bib_after: Option<String>,
        #[arg(long)]
        styles_dir: Option<PathBuf>,
        #[arg(long)]
        auto_fetch: bool,
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        repo_url: Option<String>,
        #[arg(long)]
        allow_http: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Merge adjacent or explicitly selected Zotero CSL citation fields within the same paragraph
    Merge {
        file: PathBuf,
        #[arg(long = "fields", value_delimiter = ',')]
        fields: Vec<String>,
        #[arg(long)]
        adjacent: bool,
        #[arg(long)]
        style_mode: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum CiteStylesCmd {
    /// List installed local Zotero .csl styles (or built-in journal alias catalog with --builtin-only)
    List {
        #[arg(long)]
        format: Option<String>,
        #[arg(long)]
        styles_dir: Option<PathBuf>,
        #[arg(long)]
        builtin_only: bool,
        #[arg(long)]
        json: bool,
    },
    /// Search installed .csl styles and built-in journal aliases by keyword (or remote index with --remote)
    Search {
        query: String,
        #[arg(long)]
        remote: bool,
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        index_url: Option<String>,
        #[arg(long)]
        allow_http: bool,
        #[arg(long)]
        styles_dir: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Show metadata for a .csl file, installed style slug, Zotero URI, or journal alias
    Info {
        style: String,
        #[arg(long)]
        styles_dir: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Validate a local .csl file header and atomically install it into Zotero styles directory
    Install {
        csl_file: PathBuf,
        #[arg(long)]
        styles_dir: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Fetch a remote .csl style from Zotero Style Repository, csl-cn, custom repo URL, or direct URL
    Fetch {
        slug_or_url: String,
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        repo_url: Option<String>,
        #[arg(long)]
        allow_http: bool,
        #[arg(long)]
        styles_dir: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Safely remove an installed .csl style by slug from the local styles directory
    Remove {
        slug: String,
        #[arg(long)]
        styles_dir: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum CitePrefsCmd {
    /// Read ZOTERO_PREF_* document preferences and customXml metadata
    Get {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Update ZOTERO_PREF_* style, locale, fieldType, noteType, and boolean flags
    Set {
        file: PathBuf,
        #[arg(long)]
        style: Option<String>,
        #[arg(long)]
        locale: Option<String>,
        #[arg(long)]
        has_bibliography: Option<bool>,
        #[arg(long)]
        delay_citation_updates: Option<bool>,
        #[arg(long)]
        automatic_journal_abbreviations: Option<bool>,
        #[arg(long)]
        store_references: Option<bool>,
        #[arg(long)]
        field_type: Option<String>,
        #[arg(long)]
        note_type: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum FigureCmd {
    /// List DrawingML figures with paragraph index, rId, media target, and dimensions
    List {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Replace an existing figure's image binary while preserving aspect ratio (supports PNG/JPEG)
    Replace {
        file: PathBuf,
        #[arg(long)]
        figure: usize,
        #[arg(long)]
        image: PathBuf,
        #[arg(long)]
        width_cm: Option<f64>,
        #[arg(long)]
        height_cm: Option<f64>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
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
        file: PathBuf,
        #[arg(long)]
        from: Option<usize>,
        #[arg(long, allow_hyphen_values = true)]
        delta: Option<isize>,
        #[arg(long)]
        map: Option<String>,
        #[arg(long = "cross-docs", num_args = 1..)]
        cross_docs: Vec<PathBuf>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        track: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Auto-sync figure numbers (supports Fig. 1, fig1, Fig. S1, 图1-2, bilingual captions, ranges & lists)
    Sync {
        file: PathBuf,
        #[arg(long, default_value = "main")]
        scope: String,
        #[arg(long)]
        numbering: Option<String>,
        #[arg(long)]
        chapter: Option<String>,
        #[arg(long)]
        label: Option<String>,
        #[arg(long = "cross-docs", num_args = 1..)]
        cross_docs: Vec<PathBuf>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        track: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Physically delete/reorder figure+caption blocks (e.g. --delete 1-2 or --delete 4) and auto-sync all cross-references
    Reorder {
        file: PathBuf,
        #[arg(long, default_value = "main")]
        scope: String,
        #[arg(long)]
        order: Option<String>,
        #[arg(long)]
        delete: Option<String>,
        #[arg(long)]
        numbering: Option<String>,
        #[arg(long)]
        chapter: Option<String>,
        #[arg(long)]
        label: Option<String>,
        #[arg(long = "cross-docs", num_args = 1..)]
        cross_docs: Vec<PathBuf>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        track: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Upgrade plain-text figure captions & prose mentions into Word native bookmarks + SEQ/REF fields
    Link {
        file: PathBuf,
        #[arg(long, default_value = "main")]
        scope: String,
        #[arg(long)]
        numbering: Option<String>,
        #[arg(long)]
        label: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Edit DrawingML figure properties (alt-text, title, width/height/scale, wrap, alignment)
    Props {
        file: PathBuf,
        #[arg(long, alias = "figure")]
        index: Option<usize>,
        #[arg(long)]
        rid: Option<String>,
        #[arg(long)]
        caption: Option<String>,
        #[arg(long)]
        descr: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        width_cm: Option<f64>,
        #[arg(long)]
        width_pt: Option<f64>,
        #[arg(long)]
        width_in: Option<f64>,
        #[arg(long)]
        height_cm: Option<f64>,
        #[arg(long)]
        scale: Option<f64>,
        #[arg(long)]
        allow_overflow: bool,
        #[arg(long)]
        wrap: Option<String>,
        #[arg(long, alias = "h-align")]
        align: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Audit embedded figures for DPI, PNG alpha transparency, aspect distortion, missing alt-text, margin overflow, and --source-dir SHA-256 staleness
    Audit {
        file: PathBuf,
        #[arg(long)]
        source_dir: Option<PathBuf>,
        #[arg(long, default_value_t = 300.0)]
        min_dpi: f64,
        #[arg(long)]
        require_opaque: bool,
        #[arg(long)]
        fix_overflow: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum XrefCmd {
    /// List native Word SEQ and REF cross-reference fields
    List {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Recompute native Word SEQ/REF/PAGEREF and TOC/TOF/LOT display text (quiet-open by default)
    Sync {
        file: PathBuf,
        #[arg(long)]
        update_fields_on_open: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum EqCmd {
    /// Auto-sync equation numbers 1..N (or chapter-numbered e.g. #(1-2) / 式(1-2)) across <m:eqArr> and prose mentions
    Sync {
        file: PathBuf,
        #[arg(long)]
        numbering: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        track: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Link equation blocks and prose Eq. (N) / 式(1-2) mentions into bookmarks + SEQ/REF fields
    Link {
        file: PathBuf,
        #[arg(long)]
        numbering: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum FootnoteCmd {
    /// List footnotes (or --endnote for endnotes) with paragraph reference index
    List {
        file: PathBuf,
        #[arg(long)]
        endnote: bool,
        #[arg(long)]
        json: bool,
    },
    /// Add a footnote (or --endnote) anchored to a paragraph or after --after text
    Add {
        file: PathBuf,
        #[arg(long)]
        para: Option<String>,
        #[arg(long)]
        anchor: Option<String>,
        #[arg(long)]
        after: Option<String>,
        #[arg(long)]
        text: String,
        #[arg(long)]
        endnote: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Delete a footnote (or --endnote) by numeric ID
    Delete {
        file: PathBuf,
        #[arg(long)]
        id: u64,
        #[arg(long)]
        endnote: bool,
        #[arg(long)]
        allow_citation_delete: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Migrate footnotes <-> endnotes with collision-free IDs (preserving citations & formatting)
    Convert {
        file: PathBuf,
        #[arg(long)]
        id: Option<u64>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        to: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Configure <w:footnotePr> / <w:endnotePr> numbering restart, format, and start on a section or settings.xml
    Props {
        file: PathBuf,
        #[arg(long, default_value = "footnote")]
        kind: String,
        #[arg(long)]
        section: Option<usize>,
        #[arg(long)]
        restart: Option<String>,
        #[arg(long)]
        num_fmt: Option<String>,
        #[arg(long)]
        num_start: Option<u32>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum LinkCmd {
    /// List all hyperlinks and resolved URLs/anchors
    List {
        file: PathBuf,
        #[arg(long)]
        part: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Wrap target text in a paragraph as an external hyperlink
    Add {
        file: PathBuf,
        #[arg(long)]
        para: Option<String>,
        #[arg(long)]
        anchor: Option<String>,
        #[arg(long, alias = "text")]
        target_text: String,
        #[arg(long)]
        url: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Atomically update an external hyperlink target URL in part .rels and optional display text
    Update {
        file: PathBuf,
        #[arg(long)]
        new_url: String,
        #[arg(long)]
        old_url: Option<String>,
        #[arg(long)]
        r_id: Option<String>,
        #[arg(long)]
        update_text: bool,
        #[arg(long)]
        new_text: Option<String>,
        #[arg(long)]
        part: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        no_backup: bool,
    },
    /// Validate all hyperlinks against part .rels
    Check {
        file: PathBuf,
        #[arg(long)]
        part: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ExportCmd {
    /// Export .docx to PDF via Word or headless LibreOffice
    Pdf {
        file: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Render .docx or .pdf pages to PNG images at --dpi
    Pages {
        file: PathBuf,
        #[arg(long)]
        out_dir: PathBuf,
        #[arg(long, default_value_t = 150)]
        dpi: u32,
        #[arg(long)]
        json: bool,
    },
    /// Export .docx to clean GFM Markdown (headings, lists, tables, OMML math, footnotes, comments, media)
    Md {
        file: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        extract_media: Option<PathBuf>,
        #[arg(long, default_value = "final")]
        view: String,
        #[arg(long)]
        frontmatter: bool,
        #[arg(long)]
        include_comments: bool,
        #[arg(long)]
        section: Option<String>,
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
        file: PathBuf,
        #[arg(long)]
        after: Option<String>,
        #[arg(long)]
        before: Option<String>,
        #[arg(long)]
        latex: String,
        #[arg(long)]
        label: Option<String>,
        #[arg(long, default_value = "tabs")]
        layout: String,
        #[arg(long)]
        seq: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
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
        commit: CommitArgs,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Update paper size (a4|letter), orientation, margins, line numbering, and CJK docGrid
    Page {
        file: PathBuf,
        #[arg(long)]
        paper: Option<String>,
        #[arg(long)]
        orientation: Option<String>,
        #[arg(long)]
        margin: Option<String>,
        #[arg(long)]
        margin_top: Option<String>,
        #[arg(long)]
        margin_bottom: Option<String>,
        #[arg(long)]
        margin_left: Option<String>,
        #[arg(long)]
        margin_right: Option<String>,
        #[arg(long)]
        line_numbers: Option<String>,
        #[arg(long)]
        line_number_font: Option<String>,
        #[arg(long)]
        line_number_size: Option<String>,
        #[arg(long)]
        line_number_color: Option<String>,
        #[arg(long)]
        doc_grid: Option<String>,
        #[arg(long)]
        lines_per_page: Option<u32>,
        #[arg(long)]
        chars_per_line: Option<u32>,
        #[arg(long)]
        columns: Option<u32>,
        #[arg(long)]
        col_space: Option<String>,
        #[arg(long, action = clap::ArgAction::Set, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        col_sep: Option<bool>,
        #[arg(long)]
        section: Option<usize>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Apply a built-in typography preset (nature-manuscript | nature-cover-letter | cn-thesis)
    Preset {
        file: PathBuf,
        preset: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List document sections (<w:sectPr>) with orientation, size, margins, and page numbering
    Sections {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Insert a page break paragraph after target paragraph
    PageBreak {
        file: PathBuf,
        #[arg(long)]
        after: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Insert a page, column, or typed section break (continuous|column|even|odd|page|next-page) after target paragraph
    Break {
        file: PathBuf,
        #[arg(long)]
        after: String,
        #[arg(long)]
        kind: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Wrap a paragraph range pA..pB inside its own Landscape section
    Landscape {
        file: PathBuf,
        #[arg(long)]
        range: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Configure page numbering format, restart value, and titlePg on a section
    PageNum {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        section: usize,
        #[arg(long)]
        format: Option<String>,
        #[arg(long)]
        restart: Option<u32>,
        #[arg(long, action = clap::ArgAction::Set)]
        title_pg: Option<bool>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List styles defined in word/styles.xml
    Styles {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Create/update a named style (supports CN/EN aliases) and optionally apply to --range
    StyleSet {
        file: PathBuf,
        #[arg(long)]
        style_id: String,
        #[arg(long)]
        range: Option<String>,
        #[arg(long)]
        font: Option<String>,
        #[arg(long)]
        east_asia: Option<String>,
        #[arg(long)]
        size: Option<String>,
        #[arg(long, action = clap::ArgAction::Set)]
        bold: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set)]
        italic: Option<bool>,
        #[arg(long)]
        color: Option<String>,
        #[arg(long)]
        align: Option<String>,
        #[arg(long)]
        sync_numbering: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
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
        file: PathBuf,
        #[arg(long, default_value = "toc")]
        kind: String,
        #[arg(long)]
        after: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        levels: Option<String>,
        #[arg(long)]
        label: Option<String>,
        #[arg(long, action = clap::ArgAction::Set, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        populate: Option<bool>,
        #[arg(long)]
        no_populate: bool,
        #[arg(long)]
        wrap_sdt: bool,
        #[arg(long)]
        harden_styles: bool,
        #[arg(long)]
        update_fields_on_open: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Harden TOC1-TOC3 & TableofFigures styles with Latin+CJK fonts and right-aligned dot-leader tab stops
    TocStyles {
        file: PathBuf,
        #[arg(long)]
        latin_font: Option<String>,
        #[arg(long)]
        cjk_font: Option<String>,
        #[arg(long)]
        levels: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Harden Bibliography and Zotero Bibliography styles (Latin/CJK fonts, `snapToGrid=0`, hanging indent), clear stale paragraph-level `w:firstLine` / `w:firstLineChars`, and normalize `<w:pPr><w:rPr>`
    BibStyle {
        file: PathBuf,
        #[arg(long)]
        latin_font: Option<String>,
        #[arg(long)]
        cjk_font: Option<String>,
        #[arg(long)]
        hanging_indent: Option<String>,
        #[arg(long)]
        space_before_twips: Option<u32>,
        #[arg(long)]
        space_after_twips: Option<u32>,
        #[arg(long)]
        line_spacing: Option<String>,
        /// Target bibliography font size (e.g. `7.5pt`, `六号`, `10.5pt`) synchronized onto styles and bibliography runs
        #[arg(long)]
        size: Option<String>,
        /// Insert <w:keepNext/> on numbered CJK bibliography entries followed by unnumbered parallel English entries
        #[arg(long)]
        keep_next_bilingual: bool,
        #[arg(long)]
        create_zotero_bib: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Remove stray inline <w:outlineLvl> from non-heading paragraphs while preserving real headings
    CleanOutline {
        file: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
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
        /// Replace ASCII `-` inside `<m:t>` with Unicode minus U+2212 (`−`); defaults to `false` unless `--fix-minus` is passed
        #[arg(long)]
        fix_minus: bool,
        /// Normalize `<m:sty>` style tags on math runs and split merged operator+identifier runs (default `true`)
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        normalize_sty: bool,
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
        file: PathBuf,
        #[arg(long)]
        text: Option<String>,
        #[arg(long, default_value = "C0C0C0")]
        color: String,
        #[arg(long, default_value_t = -45, allow_hyphen_values = true)]
        angle: i32,
        #[arg(long, default_value = "Times New Roman")]
        font: String,
        #[arg(long, default_value_t = 0)]
        size: u16,
        #[arg(long)]
        clear: bool,
        #[arg(long)]
        section: Option<usize>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Set or clear <w:pgBorders> page borders on document sections
    PageBorder {
        file: PathBuf,
        #[arg(long, default_value = "single")]
        style: String,
        #[arg(long, default_value = "000000")]
        color: String,
        #[arg(long, default_value_t = 12)]
        sz: u32,
        #[arg(long, default_value_t = 24)]
        space: u32,
        #[arg(long)]
        offset_from: Option<String>,
        #[arg(long)]
        clear: bool,
        #[arg(long)]
        section: Option<usize>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Inspect word/fontTable.xml declarations, embedded font targets, and unembedded non-standard fonts (or clean unused entries)
    Fonts {
        file: PathBuf,
        /// Remove unused <w:font> entries from word/fontTable.xml and orphaned font embeds from fontTable.xml.rels
        #[arg(long)]
        clean_unused: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ListCmd {
    /// List native numbering.xml bulleted/numbered/outline paragraphs
    Ls {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Insert native Word numbering.xml list items (supports level:text items, --num-id continuation, and --restart)
    Add {
        file: PathBuf,
        #[arg(long, default_value = "bullet")]
        kind: String,
        #[arg(long)]
        after: Option<String>,
        #[arg(long = "items", alias = "item")]
        items: Vec<String>,
        #[arg(long, default_value = "|")]
        delimiter: String,
        #[arg(long)]
        num_id: Option<u64>,
        #[arg(long)]
        restart: bool,
        #[arg(long)]
        start: Option<u64>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Rebind a range of numbered paragraphs onto a fresh <w:num> with <w:startOverride>
    Restart {
        file: PathBuf,
        #[arg(long)]
        range: String,
        #[arg(long, default_value_t = 1)]
        start: u64,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum HeaderFooterCmd {
    /// List per-section header/footer bindings, sharing status, titlePg, and evenAndOddHeaders
    List {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Create or update a section header/footer (supports {{PAGE}}, {{NUMPAGES}}, {{STYLEREF:...}})
    Set {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        section: usize,
        #[arg(long, default_value = "default")]
        kind: String,
        #[arg(long)]
        text: Option<String>,
        #[arg(long)]
        align: Option<String>,
        #[arg(long)]
        page_num: bool,
        #[arg(long)]
        num_pages: bool,
        #[arg(long)]
        style_ref: Option<String>,
        #[arg(long)]
        title_pg: Option<bool>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Unlink a section header/footer from earlier sections by cloning into a fresh part
    Unlink {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        section: usize,
        #[arg(long, default_value = "default")]
        kind: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum SdtCmd {
    /// List all <w:sdt> Content Controls with index, id, tag, alias, kind, lock status, and text preview
    List {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Inspect full text and metadata of a single <w:sdt> Content Control
    Get {
        file: PathBuf,
        #[arg(long)]
        idx: Option<usize>,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        alias: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Update text inside a <w:sdt> Content Control (preserving <w:sdtPr>, dataBinding, tag, and rPr)
    Set {
        file: PathBuf,
        #[arg(long)]
        idx: Option<usize>,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        alias: Option<String>,
        #[arg(long)]
        text: String,
        #[arg(long)]
        force: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum TextboxCmd {
    /// List textboxes (<wps:txbx> / <v:textbox>) with Choice/Fallback sync status and text preview
    List {
        file: PathBuf,
        #[arg(long)]
        part: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Read paragraphs and full text of a single textbox
    Read {
        file: PathBuf,
        #[arg(long)]
        part: Option<String>,
        #[arg(long)]
        idx: Option<usize>,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        anchor: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Replace text inside a textbox while keeping <mc:Choice> and <mc:Fallback> synchronized
    ReplaceText {
        file: PathBuf,
        #[arg(long)]
        part: Option<String>,
        #[arg(long)]
        idx: Option<usize>,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        anchor: Option<String>,
        #[arg(long)]
        old: Option<String>,
        #[arg(long)]
        new: String,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        plain: bool,
        #[arg(long)]
        track: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum BookmarkCmd {
    /// List bookmarks in word/document.xml (excludes internal _GoBack/_Ref* unless --all)
    List {
        file: PathBuf,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// Add a <w:bookmarkStart>/<w:bookmarkEnd> pair wrapping target text or a whole paragraph
    Add {
        file: PathBuf,
        #[arg(long)]
        para: Option<String>,
        #[arg(long)]
        anchor: Option<String>,
        #[arg(long)]
        name: String,
        #[arg(long)]
        text: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Delete a bookmark by --name or --id
    Delete {
        file: PathBuf,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        id: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum TemplateCmd {
    /// Scan body, tables, headers, footers, and notes for {{key}} placeholders and syntax warnings
    Inspect {
        file: PathBuf,
        #[arg(long)]
        include_sdt: bool,
        #[arg(long)]
        json: bool,
    },
    /// Substitute {{key}} scalar and {{#array}}...{{/array}} table-row placeholders from a JSON file
    Fill {
        file: PathBuf,
        #[arg(long)]
        data: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        strict: bool,
        #[arg(long)]
        rich: bool,
        #[arg(long)]
        track: bool,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        include_sdt: bool,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum MetaCmd {
    /// Read core.xml, app.xml, and non-Zotero custom.xml properties
    Get {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Update core.xml, app.xml, and non-Zotero custom.xml properties (preserving ZOTERO_PREF_*)
    Set {
        file: PathBuf,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        creator: Option<String>,
        #[arg(long)]
        subject: Option<String>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        keywords: Option<String>,
        #[arg(long)]
        category: Option<String>,
        #[arg(long = "last-modified-by")]
        last_modified_by: Option<String>,
        #[arg(long)]
        company: Option<String>,
        #[arg(long)]
        manager: Option<String>,
        #[arg(long = "custom")]
        custom: Vec<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum StyleCmd {
    /// Import styles (plus transitive basedOn/link/next dependencies) and optional theme from a reference .docx
    Import {
        file: PathBuf,
        #[arg(long)]
        from: PathBuf,
        #[arg(long, value_delimiter = ',')]
        styles: Vec<String>,
        #[arg(long)]
        include_theme: bool,
        #[arg(long)]
        overwrite: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ChartCmd {
    /// List native DrawingML charts in a .docx package
    List {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Inspect chart type, title, axes, series data, formulas, and embedded .xlsx link
    Inspect {
        file: PathBuf,
        #[arg(long, default_value = "0")]
        index: String,
        #[arg(long)]
        json: bool,
    },
    /// Surgically update chart title, series name, cached categories/values, and embedded .xlsx cells
    UpdateData {
        file: PathBuf,
        #[arg(long, default_value = "0")]
        index: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        series: Option<usize>,
        #[arg(long)]
        series_name: Option<String>,
        #[arg(long)]
        values: Option<String>,
        #[arg(long)]
        categories: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

static CLI_DIFF_PREVIEW: AtomicBool = AtomicBool::new(false);

fn make_commit(
    dry_run: bool,
    word_sync: bool,
    cfg: &WordxConfig,
    if_match: Option<String>,
) -> CommitOptions {
    CommitOptions {
        dry_run,
        word_sync,
        session_backup: cfg.session_backup,
        expected_sha256: if_match,
        diff: CLI_DIFF_PREVIEW.load(Ordering::Relaxed),
    }
}

fn make_commit_args(args: &CommitArgs, cfg: &WordxConfig) -> CommitOptions {
    CommitOptions {
        dry_run: args.dry_run,
        word_sync: args.word_sync,
        session_backup: !args.no_backup && cfg.session_backup,
        expected_sha256: args.if_match.clone(),
        diff: CLI_DIFF_PREVIEW.load(Ordering::Relaxed),
    }
}

pub(crate) fn render_completions(shell: Shell) -> Vec<u8> {
    let builder = std::thread::Builder::new().stack_size(8 * 1024 * 1024);
    if let Ok(handle) = builder.spawn(move || {
        let mut cmd = Cli::command();
        let mut buf = Vec::new();
        generate(shell, &mut cmd, "wordx", &mut buf);
        buf
    }) {
        if let Ok(buf) = handle.join() {
            return buf;
        }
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
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let code = if err.use_stderr() {
                EXIT_RUNTIME_ERROR
            } else {
                EXIT_OK
            };
            let _ = err.print();
            return code;
        }
    };
    CLI_DIFF_PREVIEW.store(cli.diff, Ordering::Relaxed);
    let cfg = WordxConfig::load();

    let result = match cli.command {
        Commands::New {
            file,
            preset,
            from_dotx,
            from_md,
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
                author,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_edit_replace(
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
                author.as_deref().unwrap_or(&cfg.author),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            EditCmd::InsertAfter {
                file,
                para,
                anchor,
                text,
                output,
                plain,
                track,
                preserve_heading_props,
                author,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_edit_insert(
                &file,
                output.as_deref(),
                para.as_deref(),
                anchor.as_deref(),
                false,
                &text,
                plain,
                track,
                preserve_heading_props,
                author.as_deref().unwrap_or(&cfg.author),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            EditCmd::InsertBefore {
                file,
                para,
                anchor,
                text,
                output,
                plain,
                track,
                preserve_heading_props,
                author,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_edit_insert(
                &file,
                output.as_deref(),
                para.as_deref(),
                anchor.as_deref(),
                true,
                &text,
                plain,
                track,
                preserve_heading_props,
                author.as_deref().unwrap_or(&cfg.author),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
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
                commit,
                json,
            } => cmd_format_text_with_scope(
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
                make_commit_args(&commit, &cfg),
                json,
            ),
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
                commit,
                json,
            } => cmd_format_para_with_scope(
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
                make_commit_args(&commit, &cfg),
                json,
            ),
            FormatCmd::Page {
                file,
                paper,
                orientation,
                margin,
                margin_top,
                margin_bottom,
                margin_left,
                margin_right,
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
                section,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_format_page(
                &file,
                output.as_deref(),
                paper.as_deref(),
                orientation.as_deref(),
                margin.as_deref(),
                margin_top.as_deref(),
                margin_bottom.as_deref(),
                margin_left.as_deref(),
                margin_right.as_deref(),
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
                section,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FormatCmd::Preset {
                file,
                preset,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_format_preset(
                &file,
                output.as_deref(),
                &preset,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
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
            TableCmd::Sync {
                file,
                scope,
                numbering,
                chapter,
                label,
                cross_docs,
                output,
                track,
                author,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_table_sync(
                &file,
                output.as_deref(),
                &scope,
                numbering.as_deref(),
                chapter.as_deref(),
                label.as_deref(),
                &cross_docs,
                track,
                author.as_deref().unwrap_or(&cfg.author),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            TableCmd::Reorder {
                file,
                scope,
                order,
                delete,
                numbering,
                chapter,
                label,
                cross_docs,
                output,
                track,
                author,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_table_reorder(
                &file,
                output.as_deref(),
                &scope,
                order.as_deref(),
                delete.as_deref(),
                numbering.as_deref(),
                chapter.as_deref(),
                label.as_deref(),
                &cross_docs,
                track,
                author.as_deref().unwrap_or(&cfg.author),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            TableCmd::Link {
                file,
                scope,
                numbering,
                label,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_table_link(
                &file,
                output.as_deref(),
                &scope,
                numbering.as_deref(),
                label.as_deref(),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            TableCmd::Style {
                file,
                table,
                preset,
                no_repeat_header,
                allow_row_split,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_table_style(
                &file,
                output.as_deref(),
                table,
                &preset,
                !no_repeat_header,
                !allow_row_split,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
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
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_table_props(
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
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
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
            CiteCmd::Inject {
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
            } => {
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
            FigureCmd::Sync {
                file,
                scope,
                numbering,
                chapter,
                label,
                cross_docs,
                output,
                track,
                author,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_figure_sync(
                &file,
                output.as_deref(),
                &scope,
                numbering.as_deref(),
                chapter.as_deref(),
                label.as_deref(),
                &cross_docs,
                track,
                author.as_deref().unwrap_or(&cfg.author),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FigureCmd::Reorder {
                file,
                scope,
                order,
                delete,
                numbering,
                chapter,
                label,
                cross_docs,
                output,
                track,
                author,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_figure_reorder(
                &file,
                output.as_deref(),
                &scope,
                order.as_deref(),
                delete.as_deref(),
                numbering.as_deref(),
                chapter.as_deref(),
                label.as_deref(),
                &cross_docs,
                track,
                author.as_deref().unwrap_or(&cfg.author),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FigureCmd::Link {
                file,
                scope,
                numbering,
                label,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_figure_link(
                &file,
                output.as_deref(),
                &scope,
                numbering.as_deref(),
                label.as_deref(),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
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
            XrefCmd::Sync {
                file,
                update_fields_on_open,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_xref_sync(
                &file,
                output.as_deref(),
                update_fields_on_open,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
        },
        Commands::Eq { action } => match action {
            EqCmd::Sync {
                file,
                numbering,
                output,
                track,
                author,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_eq_sync(
                &file,
                output.as_deref(),
                numbering.as_deref(),
                track,
                author.as_deref().unwrap_or(&cfg.author),
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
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
                no_backup,
            } => {
                let mut commit = make_commit(dry_run, word_sync, &cfg, if_match);
                if no_backup {
                    commit.session_backup = false;
                }
                cmd_link_update(
                    &file,
                    output.as_deref(),
                    old_url.as_deref(),
                    r_id.as_deref(),
                    &new_url,
                    update_text,
                    new_text.as_deref(),
                    part.as_deref(),
                    commit,
                    json,
                )
            }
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
            MetaCmd::Set {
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
            } => {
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
            StyleCmd::Import {
                file,
                from,
                styles,
                include_theme,
                overwrite,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_style_import(
                &file,
                output.as_deref(),
                &from,
                &styles,
                include_theme,
                overwrite,
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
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
            dry_run,
            if_match,
            json,
        } => cmd_sync_frontmatter(
            &source,
            &targets,
            paragraphs,
            check_only,
            make_commit(dry_run, false, &cfg, if_match),
            json,
        ),
        Commands::Doctor { json } => cmd_doctor(json),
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
            read_only,
            toolsets,
            untrusted_fence,
            no_overwrite,
        } => mcp::cmd_mcp(
            &allow_dirs,
            read_only,
            &toolsets,
            untrusted_fence,
            no_overwrite,
            &cfg,
        ),
    };

    match result {
        Ok(()) => {
            if let Err(err) = output::flush_stdout_ignoring_broken_pipe() {
                use std::io::Write;
                let _ = writeln!(std::io::stderr(), "error: failed flushing stdout: {err}");
                return EXIT_RUNTIME_ERROR;
            }
            EXIT_OK
        }
        Err(err) => {
            use std::io::Write;
            let code = classify_error_exit_code(&err);
            let _ = writeln!(std::io::stderr(), "error: {err}");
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
                let default_cli = Cli::try_parse_from(["wordx", "mcp"]).unwrap();
                assert!(matches!(
                    default_cli.command,
                    Commands::Mcp {
                        no_overwrite: false,
                        ..
                    }
                ));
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
    fn cli_parses_v14_ranges_lists_pt_spacing_fit_text_clear_char_spacing_and_batch_help() {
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
    fn cli_parses_issues_271_272_275_276_flags_and_conflicts() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                // Issue #271: format para --first-line conflicts with --hanging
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

                // Issue #272: edit insert-after / insert-before --preserve-heading-props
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
                        action:
                            EditCmd::InsertAfter {
                                preserve_heading_props,
                                ..
                            },
                    } => assert!(preserve_heading_props),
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
                        action:
                            EditCmd::InsertBefore {
                                preserve_heading_props,
                                ..
                            },
                    } => assert!(!preserve_heading_props),
                    _ => panic!("expected EditCmd::InsertBefore"),
                }

                // Issue #275 / #310: read --para parses and composes cleanly with --range and --section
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

                // Issue #276: format text --replace-font, format fonts --clean-unused,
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
    fn cli_parses_v17_issues_306_to_320_and_validates_command_tree() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                use clap::CommandFactory;

                // Validate entire clap Command tree (no duplicate flags or invalid conflicts).
                Cli::command().debug_assert();

                // #306: sanitize --strip-metadata / --keep-metadata mutual exclusion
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
                match san_cli.command {
                    Commands::Sanitize {
                        keep_metadata,
                        strip_metadata,
                        commit,
                        ..
                    } => {
                        assert!(keep_metadata);
                        assert!(!strip_metadata);
                        assert!(commit.no_backup);
                    }
                    _ => panic!("expected Commands::Sanitize"),
                }

                // #307: format compat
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

                // #316: format para --clear-tabs + --help mentions atleast:<N>pt & tw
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

                // #310 / #320: format math, search, lint, locate, review list ScopeFilterArgs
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

                // #315 & #317: math render/list/replace/delete, cite remove/edit --allow-delete, edit split-para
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

                // #318: figure insert extended caption/align/name flags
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
}
