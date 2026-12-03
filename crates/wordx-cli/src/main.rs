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
    cmd_cite_db_info_with_opts, cmd_cite_edit_in_library, cmd_cite_export_bib,
    cmd_cite_import_with_opts, cmd_cite_inject_with_bbt_and_library, cmd_cite_list_libraries,
    cmd_cite_merge, cmd_cite_prefs_get, cmd_cite_prefs_set, cmd_cite_relink,
    cmd_cite_repair_with_options, cmd_cite_search_with_bbt_and_library, cmd_cite_styles_info,
    cmd_cite_styles_install, cmd_cite_styles_list, cmd_cite_styles_search, cmd_cite_switch_style,
    cmd_cite_sync_itemdata, cmd_cite_sync_preview, cmd_cite_unformat_endnote,
    cmd_cite_upgrade_temp_in_library, parse_citation_mode,
};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::{Shell, generate};
use commands::{
    CommitOptions, EXIT_OK, EXIT_RUNTIME_ERROR, FailOn, ReadFormat, ReadSliceOptions, ReadView,
    classify_error_exit_code, cmd_check_dir, cmd_cite_list, cmd_cite_unlink_with_opts,
    cmd_comments_list, cmd_doctor, cmd_inspect, cmd_lint, cmd_locate, cmd_math_render, cmd_merge,
    cmd_new_full, cmd_outline, cmd_read_with_opts, cmd_stats_with_opts, cmd_template_fill,
    cmd_template_inspect, cmd_textbox_list, cmd_textbox_read, cmd_textbox_replace_text, cmd_undo,
    cmd_validate, cmd_validate_with_opts,
};
use config::WordxConfig;
use doc_cmds::{
    cmd_bookmark_add, cmd_bookmark_delete, cmd_bookmark_list, cmd_chart_inspect, cmd_chart_list,
    cmd_chart_update_data, cmd_export_md_with_opts, cmd_export_pages, cmd_export_pdf,
    cmd_footnote_add, cmd_footnote_convert, cmd_footnote_delete, cmd_footnote_list,
    cmd_footnote_props, cmd_link_add, cmd_link_check, cmd_link_list, cmd_link_update, cmd_list_add,
    cmd_list_ls, cmd_list_restart, cmd_math_insert_numbered, cmd_meta_get, cmd_meta_set,
    cmd_sanitize, cmd_sdt_get, cmd_sdt_list, cmd_sdt_set, cmd_split, cmd_style_import,
    cmd_sync_fields, cmd_sync_frontmatter, parse_custom_kv_args,
};
use edit_cmds::{
    cmd_comments_add, cmd_comments_delete, cmd_comments_strip, cmd_edit_append_md, cmd_edit_delete,
    cmd_edit_insert, cmd_edit_replace, cmd_review_accept_all, cmd_review_accept_all_with_part,
    cmd_review_stats, cmd_search_with_section, cmd_table_append_row, cmd_table_checkbox,
    cmd_table_list, cmd_table_read, cmd_table_set_cell,
};
use figure_cmds::{
    cmd_figure_audit_with_opts, cmd_figure_insert, cmd_figure_link, cmd_figure_list,
    cmd_figure_props, cmd_figure_renumber, cmd_figure_reorder, cmd_figure_replace, cmd_figure_sync,
    cmd_xref_list, cmd_xref_sync,
};
use format_cmds::{
    FormatBibStyleOptions, FormatTocOptions, cmd_format_bib_style, cmd_format_break,
    cmd_format_clean_outline, cmd_format_clear, cmd_format_fonts, cmd_format_fonts_clean,
    cmd_format_inspect, cmd_format_landscape, cmd_format_math, cmd_format_page,
    cmd_format_page_border, cmd_format_page_break, cmd_format_page_num, cmd_format_para_with_opts,
    cmd_format_preset, cmd_format_sections, cmd_format_style_set_with_opts, cmd_format_styles,
    cmd_format_text_with_opts, cmd_format_toc_styles, cmd_format_toc_with_opts,
    cmd_format_watermark, cmd_header_footer_list, cmd_header_footer_set, cmd_header_footer_unlink,
};
use review_cmds::{
    cmd_comments_export, cmd_comments_resolve, cmd_diff, cmd_review_accept,
    cmd_review_accept_with_part, cmd_review_export_clean, cmd_review_list,
    cmd_review_list_with_part, cmd_review_merge_feedback, cmd_review_reject, cmd_review_reject_all,
    cmd_review_reject_with_part, cmd_review_summary, cmd_review_summary_with_part,
};
use table_cmds::{
    cmd_eq_link, cmd_eq_sync, cmd_table_convert_to_text, cmd_table_delete_row_tracked,
    cmd_table_export, cmd_table_from_csv, cmd_table_insert_row, cmd_table_link, cmd_table_merge,
    cmd_table_props, cmd_table_reorder, cmd_table_set_formula, cmd_table_split, cmd_table_style,
    cmd_table_sync, cmd_table_widths,
};
use wordx_cite::{CitationAuditOptions, ZoteroSearchFilter};
use wordx_review::{HeaderFooterSlot, StatsFilterOptions};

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
        file: PathBuf,
        /// Select specific paragraphs (`p10`, `p10,p14`, `p20-p22`, `p20..p22`, `id:<paraId>`, `bm:<name>`)
        #[arg(long, conflicts_with_all = ["range", "section"])]
        para: Option<String>,
        #[arg(long)]
        range: Option<String>,
        #[arg(long)]
        section: Option<String>,
        #[arg(long)]
        part: Option<String>,
        #[arg(long, value_enum, default_value_t = ReadFormat::Md)]
        format: ReadFormat,
        #[arg(long, value_enum, default_value_t = ReadView::Final)]
        view: ReadView,
        #[arg(long)]
        inline_tables: bool,
        #[arg(long)]
        include_notes: bool,
        #[arg(long)]
        include_comments: bool,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        offset: Option<usize>,
        #[arg(long)]
        max_chars: Option<usize>,
    },
    /// Search paragraphs by text or regex with compact output
    Search {
        file: PathBuf,
        pattern: String,
        /// Target part (`body`, `all`, `header1`, `footer1`, `footnotes`, `endnotes`, `comments`, or `word/...`)
        #[arg(long)]
        part: Option<String>,
        #[arg(long)]
        section: Option<String>,
        #[arg(long)]
        regex: bool,
        #[arg(long, value_enum, default_value_t = ReadView::Final)]
        view: ReadView,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        offset: Option<usize>,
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
        file: PathBuf,
        #[arg(long, value_enum)]
        profile: Option<ProfileArg>,
        #[arg(long, value_enum, default_value_t = FailOn::None)]
        fail_on: FailOn,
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
        file: PathBuf,
        #[arg(long)]
        query: Option<String>,
        #[arg(long)]
        para: Option<String>,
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
        file: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        inspect_only: bool,
        #[arg(long)]
        anonymize_authors: Option<String>,
        #[arg(long)]
        strip_rsids: bool,
        #[arg(long)]
        prune_unused_media: bool,
        #[arg(long)]
        fix_docpr_ids: bool,
        #[arg(long)]
        strip_macros: bool,
        #[arg(long)]
        strip_external_templates: bool,
        #[arg(long)]
        strip_tracking_links: bool,
        #[arg(long)]
        strip_hidden: bool,
        #[arg(long)]
        clear_update_fields: bool,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        if_match: Option<String>,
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
    /// Surgically replace text inside a paragraph (keeps Zotero fields & math untouched)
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
        file: PathBuf,
        #[arg(long)]
        part: Option<String>,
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
        file: PathBuf,
        #[arg(long)]
        field: String,
        #[arg(long = "append-keys", value_delimiter = ',')]
        append_keys: Vec<String>,
        #[arg(long = "remove-keys", value_delimiter = ',')]
        remove_keys: Vec<String>,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        locator: Option<String>,
        #[arg(long)]
        prefix: Option<String>,
        #[arg(long)]
        suffix: Option<String>,
        #[arg(long)]
        suppress_author: bool,
        #[arg(long)]
        item_specs: Option<String>,
        #[arg(long)]
        update_attrs: Option<String>,
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long)]
        bib: Option<PathBuf>,
        #[arg(long, alias = "group")]
        library: Option<String>,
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
    /// Recompute offline Zotero display labels (nature, author-year, gbt7714-numeric, gbt7714-author-year, ieee, apa7)
    SyncPreview {
        file: PathBuf,
        #[arg(long, default_value = "nature")]
        style_mode: String,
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
    /// Search installed .csl styles and built-in journal aliases by keyword
    Search {
        query: String,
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
        file: PathBuf,
        #[arg(long)]
        image: PathBuf,
        #[arg(long)]
        para: Option<String>,
        #[arg(long)]
        anchor: Option<String>,
        #[arg(long)]
        width_cm: Option<f64>,
        #[arg(long)]
        height_cm: Option<f64>,
        #[arg(long)]
        caption: Option<String>,
        #[arg(long)]
        descr: Option<String>,
        #[arg(long, default_value = "inline")]
        wrap: String,
        #[arg(long, default_value = "center")]
        h_align: String,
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
    /// Compile a LaTeX math expression into <m:oMath> / <m:oMathPara>
    Render {
        latex: String,
        #[arg(long)]
        display: bool,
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
}

#[derive(Subcommand)]
enum FormatCmd {
    /// Inspect page margins, font/size/color distribution, and paragraph spacing
    Inspect {
        file: PathBuf,
        #[arg(long)]
        range: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Surgically update fonts, sizes (pt or 小四/五号), colors, and styles (preserves OMML & Zotero)
    Text {
        file: PathBuf,
        #[arg(long)]
        all: bool,
        /// Include paragraphs inside tables when using --all (--para and --range already target table paragraphs)
        #[arg(long)]
        include_tables: bool,
        #[arg(long)]
        range: Option<String>,
        #[arg(long)]
        para: Option<String>,
        #[arg(long)]
        anchor: Option<String>,
        #[arg(long)]
        style: Option<String>,
        #[arg(long)]
        font: Option<String>,
        #[arg(long)]
        east_asia: Option<String>,
        #[arg(long)]
        size: Option<String>,
        #[arg(long)]
        color: Option<String>,
        #[arg(long, action = clap::ArgAction::Set)]
        bold: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set)]
        italic: Option<bool>,
        #[arg(long)]
        caps: Option<String>,
        #[arg(long)]
        underline: Option<String>,
        #[arg(long)]
        highlight: Option<String>,
        /// Strip explicit character spacing (<w:spacing>) and width scaling (<w:w>) from matched runs
        #[arg(long)]
        clear_char_spacing: bool,
        #[arg(long)]
        sync_numbering: bool,
        /// Package-wide exact font rename (`FROM=TO`) across body, styles, headers/footers, notes, and word/fontTable.xml
        #[arg(long)]
        replace_font: Option<String>,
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
    /// Surgically update paragraph alignment, line spacing, indents, and style IDs
    Para {
        file: PathBuf,
        #[arg(long)]
        all: bool,
        /// Include paragraphs inside tables when using --all (--para and --range already target table paragraphs)
        #[arg(long)]
        include_tables: bool,
        #[arg(long)]
        range: Option<String>,
        #[arg(long)]
        para: Option<String>,
        #[arg(long)]
        anchor: Option<String>,
        #[arg(long)]
        style: Option<String>,
        #[arg(long)]
        align: Option<String>,
        #[arg(long)]
        line_spacing: Option<String>,
        #[arg(long)]
        space_before: Option<String>,
        #[arg(long)]
        space_after: Option<String>,
        #[arg(long, conflicts_with = "hanging")]
        first_line: Option<String>,
        #[arg(long, conflicts_with = "first_line")]
        hanging: Option<String>,
        #[arg(long)]
        left_indent: Option<String>,
        #[arg(long)]
        right_indent: Option<String>,
        #[arg(long)]
        set_style: Option<String>,
        #[arg(long, action = clap::ArgAction::Set)]
        keep_next: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set)]
        keep_lines: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set)]
        page_break_before: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set)]
        widow_control: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set)]
        auto_space_cjk: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set)]
        kinsoku: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set)]
        overflow_punct: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set)]
        bidi: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set)]
        suppress_line_numbers: Option<bool>,
        #[arg(long, alias = "outline-level")]
        outline_lvl: Option<String>,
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
    /// Clear direct run formatting overrides across a paragraph range (keeps math/fields/superscript)
    Clear {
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
    /// Harden Bibliography and Zotero Bibliography styles (Latin/CJK fonts, snapToGrid=0, hanging indent)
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
        file: PathBuf,
        #[arg(long, default_value = "Cambria Math")]
        font: String,
        #[arg(long)]
        fix_minus: bool,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        normalize_sty: bool,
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
            para,
            range,
            section,
            part,
            format,
            view,
            inline_tables,
            include_notes,
            include_comments,
            limit,
            offset,
            max_chars,
        } => cmd_read_with_opts(
            &file,
            &ReadSliceOptions {
                para: para.as_deref(),
                range: range.as_deref(),
                section: section.as_deref(),
                inline_tables,
                include_notes,
                include_comments,
            },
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
            section,
            regex,
            view,
            json,
            limit,
            offset,
            max_chars,
        } => cmd_search_with_section(
            &file,
            &pattern,
            part.as_deref(),
            section.as_deref(),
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
            json,
        } => {
            let prof = profile.map(Into::into).unwrap_or(cfg.default_profile);
            cmd_lint(&file, prof, fail_on, json)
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
        },
        Commands::Format { action } => match action {
            FormatCmd::Inspect { file, range, json } => {
                cmd_format_inspect(&file, range.as_deref(), json)
            }
            FormatCmd::Text {
                file,
                all,
                include_tables,
                range,
                para,
                anchor,
                style,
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
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_format_text_with_opts(
                &file,
                output.as_deref(),
                all,
                include_tables,
                range.as_deref(),
                para.as_deref(),
                anchor.as_deref(),
                style.as_deref(),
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
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            FormatCmd::Para {
                file,
                all,
                include_tables,
                range,
                para,
                anchor,
                style,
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
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_format_para_with_opts(
                &file,
                output.as_deref(),
                all,
                include_tables,
                range.as_deref(),
                para.as_deref(),
                anchor.as_deref(),
                style.as_deref(),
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
                make_commit(dry_run, word_sync, &cfg, if_match),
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
                range,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_format_clear(
                &file,
                output.as_deref(),
                &range,
                make_commit(dry_run, word_sync, &cfg, if_match),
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
                font,
                fix_minus,
                normalize_sty,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_format_math(
                &file,
                output.as_deref(),
                &font,
                fix_minus,
                normalize_sty,
                make_commit(dry_run, word_sync, &cfg, if_match),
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
            ReviewCmd::List { file, part, json } => match part.as_deref() {
                Some(p) => cmd_review_list_with_part(&file, Some(p), json),
                None => cmd_review_list(&file, json),
            },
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
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_cite_edit_in_library(
                &file,
                output.as_deref(),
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
                make_commit(dry_run, word_sync, &cfg, if_match),
                json,
            ),
            CiteCmd::SyncPreview {
                file,
                style_mode,
                with_bib,
                bilingual,
                author_case,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_cite_sync_preview(
                &file,
                output.as_deref(),
                &style_mode,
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
                    styles_dir,
                    json,
                } => cmd_cite_styles_search(&query, styles_dir.as_deref(), json),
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
            MathCmd::Render { latex, display } => cmd_math_render(&latex, display),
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
        },
        Commands::Locate {
            file,
            query,
            para,
            json,
        } => cmd_locate(&file, query.as_deref(), para.as_deref(), json),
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
                h_align,
                output,
                dry_run,
                word_sync,
                if_match,
                json,
            } => cmd_figure_insert(
                &file,
                output.as_deref(),
                &image,
                para.as_deref(),
                anchor.as_deref(),
                width_cm,
                height_cm,
                caption.as_deref(),
                descr.as_deref(),
                &wrap,
                &h_align,
                make_commit(dry_run, word_sync, &cfg, if_match),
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
            output,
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
            dry_run,
            word_sync,
            if_match,
            json,
        } => cmd_sanitize(
            &file,
            output.as_deref(),
            inspect_only,
            anonymize_authors.as_deref(),
            strip_rsids,
            prune_unused_media,
            fix_docpr_ids,
            strip_macros,
            strip_external_templates,
            strip_tracking_links,
            strip_hidden,
            clear_update_fields,
            make_commit(dry_run, word_sync, &cfg, if_match),
            json,
        ),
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
                                para,
                                clear_char_spacing,
                                ..
                            },
                    } => {
                        assert_eq!(para.as_deref(), Some("p0,p2"));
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

                // Issue #275: read --para parses and conflicts with --range and --section
                let read_para = Cli::try_parse_from([
                    "wordx",
                    "read",
                    "paper.docx",
                    "--para",
                    "p10,p14,p20-p22",
                    "--format",
                    "json",
                ])
                .unwrap();
                match read_para.command {
                    Commands::Read { para, .. } => {
                        assert_eq!(para.as_deref(), Some("p10,p14,p20-p22"));
                    }
                    _ => panic!("expected Commands::Read"),
                }
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "read",
                        "paper.docx",
                        "--para",
                        "p0",
                        "--range",
                        "p0-p2",
                    ])
                    .is_err()
                );
                assert!(
                    Cli::try_parse_from([
                        "wordx",
                        "read",
                        "paper.docx",
                        "--para",
                        "p0",
                        "--section",
                        "Methods",
                    ])
                    .is_err()
                );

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
                                dry_run,
                                ..
                            },
                    } => {
                        assert_eq!(replace_font.as_deref(), Some("OldFont=SimSun"));
                        assert!(dry_run);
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
}
