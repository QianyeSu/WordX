mod batch;
mod cite_cmds;
mod commands;
mod config;
mod doc_cmds;
mod edit_cmds;
mod figure_cmds;
mod format_cmds;
mod mcp;
mod review_cmds;
mod table_cmds;

use std::path::PathBuf;

use cite_cmds::{cmd_cite_db_info, cmd_cite_inject, cmd_cite_search, parse_citation_mode};
use clap::{Parser, Subcommand};
use commands::{
    CommitOptions, ReadFormat, ReadView, cmd_cite_list, cmd_cite_unlink, cmd_comments_list,
    cmd_inspect, cmd_lint, cmd_locate, cmd_math_render, cmd_read, cmd_validate,
};
use config::WordxConfig;
use doc_cmds::{
    cmd_export_pages, cmd_export_pdf, cmd_footnote_add, cmd_footnote_delete, cmd_footnote_list,
    cmd_link_add, cmd_link_check, cmd_link_list, cmd_sanitize,
};
use edit_cmds::{
    cmd_comments_add, cmd_comments_strip, cmd_edit_delete, cmd_edit_insert, cmd_edit_replace,
    cmd_review_accept_all, cmd_review_stats, cmd_search, cmd_table_append_row, cmd_table_checkbox,
    cmd_table_list, cmd_table_read, cmd_table_set_cell,
};
use figure_cmds::{
    cmd_figure_insert, cmd_figure_link, cmd_figure_list, cmd_figure_renumber, cmd_figure_reorder,
    cmd_figure_replace, cmd_figure_sync, cmd_xref_list, cmd_xref_sync,
};
use format_cmds::{
    cmd_format_inspect, cmd_format_page, cmd_format_para, cmd_format_preset, cmd_format_text,
};
use review_cmds::{
    cmd_comments_resolve, cmd_diff, cmd_review_accept, cmd_review_list, cmd_review_reject,
};
use table_cmds::{
    cmd_eq_link, cmd_eq_sync, cmd_table_delete_row, cmd_table_insert_row, cmd_table_link,
    cmd_table_reorder, cmd_table_style, cmd_table_sync,
};

use crate::batch::cmd_batch;
use crate::commands::ProfileArg;

#[derive(Parser)]
#[command(
    name = "wordx",
    version,
    about = "Surgical, zero-dependency Rust CLI for Word (.docx) manuscripts, Zotero/EndNote citations, and OMML math"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Inspect package structure, namespaces, citations, math, and revision stats
    Inspect {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Read paragraphs with compact folded math and citation markers
    Read {
        file: PathBuf,
        #[arg(long)]
        range: Option<String>,
        #[arg(long)]
        part: Option<String>,
        #[arg(long, value_enum, default_value_t = ReadFormat::Md)]
        format: ReadFormat,
        #[arg(long, value_enum, default_value_t = ReadView::Final)]
        view: ReadView,
    },
    /// Search paragraphs by text or regex with compact output
    Search {
        file: PathBuf,
        pattern: String,
        #[arg(long)]
        part: Option<String>,
        #[arg(long)]
        regex: bool,
        #[arg(long, value_enum, default_value_t = ReadView::Final)]
        view: ReadView,
        #[arg(long)]
        json: bool,
    },
    /// Validate XML well-formedness, mc:Ignorable namespaces, and citation JSON/XML integrity
    Validate {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Run academic and OOXML hygiene checks (spacing, dashes, p-values, math slashes)
    Lint {
        file: PathBuf,
        #[arg(long, value_enum)]
        profile: Option<ProfileArg>,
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
        json: bool,
    },
    /// List, add, or delete footnotes and endnotes
    Footnote {
        #[command(subcommand)]
        action: FootnoteCmd,
    },
    /// Inspect or strip identifying metadata, anonymize authors, and strip rsid attributes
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
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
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
    /// Start sandboxed Model Context Protocol (MCP) server over stdio
    Mcp {
        #[arg(long = "allow-dir")]
        allow_dirs: Vec<PathBuf>,
        #[arg(long)]
        read_only: bool,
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
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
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
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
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
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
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
        json: bool,
    },
    /// Apply a table formatting preset (e.g. three-line academic borders)
    Style {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        table: usize,
        #[arg(long, default_value = "three-line")]
        preset: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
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
        json: bool,
    },
    /// Delete a table row by index
    DeleteRow {
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        table: usize,
        #[arg(long)]
        row: usize,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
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
        json: bool,
    },
    /// Selectively accept revisions by --id or --author
    Accept {
        file: PathBuf,
        #[arg(long = "id", value_delimiter = ',')]
        ids: Vec<String>,
        #[arg(long)]
        author: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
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
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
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
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum CommentsCmd {
    /// List comments from word/comments.xml (with paragraph index & anchored text)
    List {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Add a comment (or reply) anchored to a paragraph or target substring
    Add {
        file: PathBuf,
        #[arg(long)]
        para: Option<String>,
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
    },
}

#[derive(Subcommand)]
enum CiteCmd {
    /// List detected citation and bibliography fields
    List {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Validate every citation payload (Zotero JSON escapes, EndNote XML, field balance)
    Validate {
        file: PathBuf,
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
    },
    /// Inspect discovered Zotero SQLite database path and item counts (read-only)
    DbInfo {
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Search local Zotero SQLite or external .bib/.ris file (read-only)
    Search {
        query: String,
        #[arg(long, default_value_t = 10)]
        limit: usize,
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long)]
        bib: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Inject a live Zotero CSL field, yellow placeholder, or EndNote temporary citation
    Inject {
        file: PathBuf,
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
        mode: Option<String>,
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long)]
        bib: Option<PathBuf>,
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
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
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
    /// Recompute native Word SEQ/REF cross-reference display text and enable updateFields
    Sync {
        file: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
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
        json: bool,
    },
    /// Delete a footnote (or --endnote) by numeric ID
    Delete {
        file: PathBuf,
        #[arg(long)]
        id: u64,
        #[arg(long)]
        endnote: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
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
        json: bool,
    },
    /// Validate all hyperlinks against word/_rels/document.xml.rels
    Check {
        file: PathBuf,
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
}

#[derive(Subcommand)]
enum MathCmd {
    /// Compile a LaTeX math expression into <m:oMath> / <m:oMathPara>
    Render {
        latex: String,
        #[arg(long)]
        display: bool,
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
        underline: Option<String>,
        #[arg(long)]
        highlight: Option<String>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        json: bool,
    },
    /// Surgically update paragraph alignment, line spacing, indents, and style IDs
    Para {
        file: PathBuf,
        #[arg(long)]
        all: bool,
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
        space_before: Option<f32>,
        #[arg(long)]
        space_after: Option<f32>,
        #[arg(long)]
        first_line: Option<String>,
        #[arg(long)]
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
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
        #[arg(long)]
        json: bool,
    },
    /// Update paper size (a4|letter), orientation, margins, and line numbering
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
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        word_sync: bool,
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
        json: bool,
    },
}

fn main() {
    let cli = Cli::parse();
    let cfg = WordxConfig::load();

    let result = match cli.command {
        Commands::Inspect { file, json } => cmd_inspect(&file, json),
        Commands::Read {
            file,
            range,
            part,
            format,
            view,
        } => cmd_read(&file, range.as_deref(), part.as_deref(), format, view),
        Commands::Search {
            file,
            pattern,
            part,
            regex,
            view,
            json,
        } => cmd_search(&file, &pattern, part.as_deref(), regex, view, json),
        Commands::Validate { file, json } => cmd_validate(&file, json),
        Commands::Lint {
            file,
            profile,
            json,
        } => {
            let prof = profile.map(Into::into).unwrap_or(cfg.default_profile);
            cmd_lint(&file, prof, json)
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
                author,
                dry_run,
                word_sync,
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
                author.as_deref().unwrap_or(&cfg.author),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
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
                author,
                dry_run,
                word_sync,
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
                author.as_deref().unwrap_or(&cfg.author),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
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
                author,
                dry_run,
                word_sync,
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
                author.as_deref().unwrap_or(&cfg.author),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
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
                json,
            } => cmd_edit_delete(
                &file,
                output.as_deref(),
                para.as_deref(),
                anchor.as_deref(),
                track,
                author.as_deref().unwrap_or(&cfg.author),
                allow_citation_delete,
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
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
                underline,
                highlight,
                output,
                dry_run,
                word_sync,
                json,
            } => cmd_format_text(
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
                underline.as_deref(),
                highlight.as_deref(),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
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
                output,
                dry_run,
                word_sync,
                json,
            } => cmd_format_para(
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
                space_before,
                space_after,
                first_line.as_deref(),
                hanging.as_deref(),
                left_indent.as_deref(),
                right_indent.as_deref(),
                set_style.as_deref(),
                keep_next,
                keep_lines,
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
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
                output,
                dry_run,
                word_sync,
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
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
                json,
            ),
            FormatCmd::Preset {
                file,
                preset,
                output,
                dry_run,
                word_sync,
                json,
            } => cmd_format_preset(
                &file,
                output.as_deref(),
                &preset,
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
                json,
            ),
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
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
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
            } => cmd_table_append_row(
                &file,
                output.as_deref(),
                table,
                &cells,
                &delimiter,
                markup,
                track,
                author.as_deref().unwrap_or(&cfg.author),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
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
            } => cmd_table_checkbox(
                &file,
                output.as_deref(),
                &label,
                checked,
                track,
                author.as_deref().unwrap_or(&cfg.author),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
            ),
            TableCmd::Sync {
                file,
                scope,
                numbering,
                chapter,
                label,
                output,
                track,
                author,
                dry_run,
                word_sync,
                json,
            } => cmd_table_sync(
                &file,
                output.as_deref(),
                &scope,
                numbering.as_deref(),
                chapter.as_deref(),
                label.as_deref(),
                track,
                author.as_deref().unwrap_or(&cfg.author),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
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
                output,
                track,
                author,
                dry_run,
                word_sync,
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
                track,
                author.as_deref().unwrap_or(&cfg.author),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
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
                json,
            } => cmd_table_link(
                &file,
                output.as_deref(),
                &scope,
                numbering.as_deref(),
                label.as_deref(),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
                json,
            ),
            TableCmd::Style {
                file,
                table,
                preset,
                output,
                dry_run,
                word_sync,
                json,
            } => cmd_table_style(
                &file,
                output.as_deref(),
                table,
                &preset,
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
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
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
                json,
            ),
            TableCmd::DeleteRow {
                file,
                table,
                row,
                output,
                dry_run,
                word_sync,
                json,
            } => cmd_table_delete_row(
                &file,
                output.as_deref(),
                table,
                row,
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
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
            json,
        } => cmd_batch(
            &file,
            output.as_deref(),
            &script,
            if track { Some(true) } else { None },
            author.as_deref().unwrap_or(&cfg.author),
            cfg.zotero_db_path.as_deref(),
            CommitOptions {
                dry_run,
                word_sync,
                session_backup: cfg.session_backup,
            },
            json,
        ),
        Commands::Review { action } => match action {
            ReviewCmd::Stats { file, json } => cmd_review_stats(&file, json),
            ReviewCmd::List { file, json } => cmd_review_list(&file, json),
            ReviewCmd::Accept {
                file,
                ids,
                author,
                output,
                dry_run,
                word_sync,
                json,
            } => cmd_review_accept(
                &file,
                output.as_deref(),
                ids,
                author,
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
                json,
            ),
            ReviewCmd::Reject {
                file,
                ids,
                author,
                all,
                output,
                dry_run,
                word_sync,
                json,
            } => cmd_review_reject(
                &file,
                output.as_deref(),
                ids,
                author,
                all,
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
                json,
            ),
            ReviewCmd::AcceptAll {
                file,
                output,
                strip_comments,
                dry_run,
                word_sync,
                json,
            } => cmd_review_accept_all(
                &file,
                output.as_deref(),
                strip_comments,
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
                json,
            ),
        },
        Commands::Comments { action } => match action {
            CommentsCmd::List { file, json } => cmd_comments_list(&file, json),
            CommentsCmd::Add {
                file,
                para,
                anchor,
                target_text,
                text,
                author,
                initials,
                reply_to,
                output,
                dry_run,
                word_sync,
                json,
            } => cmd_comments_add(
                &file,
                output.as_deref(),
                para.as_deref(),
                anchor.as_deref(),
                target_text.as_deref(),
                &text,
                author.as_deref().unwrap_or(&cfg.author),
                initials.as_deref(),
                reply_to.as_deref(),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
                json,
            ),
            CommentsCmd::Resolve {
                file,
                id,
                reopen,
                output,
                dry_run,
                word_sync,
                json,
            } => cmd_comments_resolve(
                &file,
                output.as_deref(),
                &id,
                reopen,
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
                json,
            ),
            CommentsCmd::Strip {
                file,
                output,
                dry_run,
                word_sync,
            } => cmd_comments_strip(
                &file,
                output.as_deref(),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
            ),
        },
        Commands::Cite { action } => match action {
            CiteCmd::List { file, json } => cmd_cite_list(&file, json),
            CiteCmd::Validate { file, json } => cmd_validate(&file, json),
            CiteCmd::Unlink {
                file,
                output,
                kinds,
                dry_run,
                word_sync,
            } => cmd_cite_unlink(
                &file,
                &output,
                &kinds,
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
            ),
            CiteCmd::DbInfo { db, json } => {
                cmd_cite_db_info(db.as_deref(), cfg.zotero_db_path.as_deref(), json)
            }
            CiteCmd::Search {
                query,
                limit,
                db,
                bib,
                json,
            } => cmd_cite_search(
                &query,
                limit,
                db.as_deref(),
                cfg.zotero_db_path.as_deref(),
                bib.as_deref(),
                json,
            ),
            CiteCmd::Inject {
                file,
                para,
                anchor,
                after,
                keys,
                label,
                mode,
                db,
                bib,
                style,
                superscript,
                output,
                track,
                author,
                dry_run,
                word_sync,
                json,
            } => {
                let parsed_mode = match mode.as_deref() {
                    Some(m) => parse_citation_mode(m),
                    None => Ok(cfg.citation_mode),
                };
                match parsed_mode {
                    Ok(m) => cmd_cite_inject(
                        &file,
                        output.as_deref(),
                        para.as_deref(),
                        anchor.as_deref(),
                        after.as_deref(),
                        &keys,
                        label.as_deref(),
                        m,
                        db.as_deref(),
                        cfg.zotero_db_path.as_deref(),
                        bib.as_deref(),
                        style.as_deref(),
                        superscript,
                        track,
                        author.as_deref().unwrap_or(&cfg.author),
                        CommitOptions {
                            dry_run,
                            word_sync,
                            session_backup: cfg.session_backup,
                        },
                        json,
                    ),
                    Err(e) => Err(e),
                }
            }
        },
        Commands::Math { action } => match action {
            MathCmd::Render { latex, display } => cmd_math_render(&latex, display),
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
                json,
            } => cmd_figure_replace(
                &file,
                output.as_deref(),
                figure,
                &image,
                width_cm,
                height_cm,
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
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
                output,
                dry_run,
                word_sync,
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
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
                json,
            ),
            FigureCmd::Renumber {
                file,
                from,
                delta,
                map,
                output,
                track,
                author,
                dry_run,
                word_sync,
                json,
            } => cmd_figure_renumber(
                &file,
                output.as_deref(),
                from,
                delta,
                map.as_deref(),
                track,
                author.as_deref().unwrap_or(&cfg.author),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
                json,
            ),
            FigureCmd::Sync {
                file,
                scope,
                numbering,
                chapter,
                label,
                output,
                track,
                author,
                dry_run,
                word_sync,
                json,
            } => cmd_figure_sync(
                &file,
                output.as_deref(),
                &scope,
                numbering.as_deref(),
                chapter.as_deref(),
                label.as_deref(),
                track,
                author.as_deref().unwrap_or(&cfg.author),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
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
                output,
                track,
                author,
                dry_run,
                word_sync,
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
                track,
                author.as_deref().unwrap_or(&cfg.author),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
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
                json,
            } => cmd_figure_link(
                &file,
                output.as_deref(),
                &scope,
                numbering.as_deref(),
                label.as_deref(),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
                json,
            ),
        },
        Commands::Xref { action } => match action {
            XrefCmd::List { file, json } => cmd_xref_list(&file, json),
            XrefCmd::Sync {
                file,
                output,
                dry_run,
                word_sync,
                json,
            } => cmd_xref_sync(
                &file,
                output.as_deref(),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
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
                json,
            } => cmd_eq_sync(
                &file,
                output.as_deref(),
                numbering.as_deref(),
                track,
                author.as_deref().unwrap_or(&cfg.author),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
                json,
            ),
            EqCmd::Link {
                file,
                numbering,
                output,
                dry_run,
                word_sync,
                json,
            } => cmd_eq_link(
                &file,
                output.as_deref(),
                numbering.as_deref(),
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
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
            json,
        } => cmd_diff(
            &old,
            &new,
            &output,
            author.as_deref().unwrap_or(&cfg.author),
            CommitOptions {
                dry_run,
                word_sync,
                session_backup: cfg.session_backup,
            },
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
                json,
            } => cmd_footnote_add(
                &file,
                output.as_deref(),
                para.as_deref(),
                anchor.as_deref(),
                after.as_deref(),
                &text,
                endnote,
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
                json,
            ),
            FootnoteCmd::Delete {
                file,
                id,
                endnote,
                output,
                dry_run,
                word_sync,
                json,
            } => cmd_footnote_delete(
                &file,
                output.as_deref(),
                id,
                endnote,
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
                json,
            ),
        },
        Commands::Sanitize {
            file,
            output,
            inspect_only,
            anonymize_authors,
            strip_rsids,
            dry_run,
            word_sync,
            json,
        } => cmd_sanitize(
            &file,
            output.as_deref(),
            inspect_only,
            anonymize_authors.as_deref(),
            strip_rsids,
            CommitOptions {
                dry_run,
                word_sync,
                session_backup: cfg.session_backup,
            },
            json,
        ),
        Commands::Link { action } => match action {
            LinkCmd::List { file, json } => cmd_link_list(&file, json),
            LinkCmd::Add {
                file,
                para,
                anchor,
                target_text,
                url,
                output,
                dry_run,
                word_sync,
                json,
            } => cmd_link_add(
                &file,
                output.as_deref(),
                para.as_deref(),
                anchor.as_deref(),
                &target_text,
                &url,
                CommitOptions {
                    dry_run,
                    word_sync,
                    session_backup: cfg.session_backup,
                },
                json,
            ),
            LinkCmd::Check { file, json } => cmd_link_check(&file, json),
        },
        Commands::Export { action } => match action {
            ExportCmd::Pdf { file, output, json } => cmd_export_pdf(&file, &output, json),
            ExportCmd::Pages {
                file,
                out_dir,
                dpi,
                json,
            } => cmd_export_pages(&file, &out_dir, dpi, json),
        },
        Commands::Mcp {
            allow_dirs,
            read_only,
        } => mcp::cmd_mcp(&allow_dirs, read_only, &cfg),
    };

    if let Err(err) = result {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}
