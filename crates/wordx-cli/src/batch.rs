use std::collections::{BTreeSet, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use wordx_pkg::{DocxPackage, sha256_file_hex};
use wordx_review::edit::{
    ReplaceTextOptions, ReplaceTextReport, VertAlignWarning, edit_replace_text_detailed,
    edit_replace_text_into_patches,
};
use wordx_review::{
    AlignKind, EditOptions, EditReport, FormatPreset, FormatReport, HeaderFooterSlot, IndentSpec,
    LineNumberMode, LineSpacingSpec, MetaSetSpec, OrientationKind, PageLayoutSpec, PaperKind,
    ParaFormatSpec, ParaScope, ParaSelector, RichMode, TextFormatSpec, edit_delete_paragraph,
    edit_insert_paragraph, format_page, format_para_into_patches, format_preset,
    format_text_into_patches, normalize_color, parse_font_size_pt, parse_length_twips,
    parse_pt_value, resolve_paragraph, resolve_scope, table_append_row,
    table_set_cell_into_patches, toggle_checkbox_into_patches,
};
use wordx_span::{DocumentIndex, OMML_NS_URI, PatchSet, ensure_part_xmlns};

use crate::cite_cmds::{
    apply_cite_bib_init, apply_cite_edit_with_specs, apply_cite_inject_with_specs,
    apply_cite_sync_preview_with_opts, build_inject_item_specs, parse_citation_mode,
    parse_preview_cite_style, resolve_inject_display_and_locator_label,
};
use crate::commands::{
    CommitOptions, apply_cite_unlink, commit_package, parse_unlink_scope, resolve_part_path,
    strip_comments_from_package,
};
use crate::doc_cmds::{
    PreparedSplit, apply_footnote_add, apply_footnote_delete_with_opts, apply_link_add,
    apply_list_add, apply_meta_set_pkg, apply_sanitize, parse_custom_json_value, prepare_split,
};
use crate::edit_cmds::{apply_comments_add, apply_edit_append_md};
use crate::figure_cmds::{
    XrefReorderOptions, apply_figure_insert, apply_figure_renumber, apply_figure_reorder,
    apply_figure_replace, apply_figure_sync, parse_renumber_rule,
};
use crate::format_cmds::{
    apply_format_clear, apply_format_landscape, apply_format_page_break, apply_format_page_num,
    apply_format_style_set, apply_format_toc, apply_header_footer_set, build_para_scope,
};
use crate::review_cmds::{apply_comments_resolve, apply_review_accept, apply_review_reject};
use crate::table_cmds::{
    apply_eq_link, apply_eq_sync, apply_table_insert_row, apply_table_link, apply_table_merge,
    apply_table_props, apply_table_reorder, apply_table_split, apply_table_style, apply_table_sync,
    apply_table_widths, build_table_props_spec, parse_usize_list,
};

fn deserialize_opt_pt_value<'de, D>(deserializer: D) -> Result<Option<f32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val: Option<serde_json::Value> = Option::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Number(n)) => {
            let raw = n.to_string();
            parse_pt_value(&raw)
                .map(Some)
                .map_err(serde::de::Error::custom)
        }
        Some(serde_json::Value::String(s)) => parse_pt_value(&s)
            .map(Some)
            .map_err(serde::de::Error::custom),
        Some(_) => Err(serde::de::Error::custom(
            "expected non-negative number or pt string (e.g. \"0pt\", \"6pt\")",
        )),
    }
}

fn deserialize_opt_usize_list<'de, D>(deserializer: D) -> Result<Option<Vec<usize>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val: Option<serde_json::Value> = Option::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let n = item.as_u64().ok_or_else(|| {
                    serde::de::Error::custom("index array entries must be non-negative integers")
                })?;
                let idx = usize::try_from(n)
                    .map_err(|_| serde::de::Error::custom("index value overflow"))?;
                out.push(idx);
            }
            if out.is_empty() {
                return Err(serde::de::Error::custom("index array cannot be empty"));
            }
            Ok(Some(out))
        }
        Some(serde_json::Value::String(s)) => parse_usize_list(&s, "indices")
            .map(Some)
            .map_err(serde::de::Error::custom),
        Some(_) => Err(serde::de::Error::custom(
            "expected integer array or range string (e.g. \"1-6\", \"0,2-4\")",
        )),
    }
}

#[derive(Debug, Deserialize)]
pub struct BatchScript {
    #[serde(default)]
    pub track_changes: Option<bool>,
    #[serde(default)]
    pub author: Option<String>,
    pub ops: Vec<BatchOp>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BatchOp {
    ReplaceText {
        #[serde(default)]
        part: Option<String>,
        #[serde(default)]
        para: Option<String>,
        #[serde(default)]
        anchor: Option<String>,
        old: String,
        new: String,
        #[serde(default)]
        all: bool,
        #[serde(default)]
        plain: bool,
        #[serde(default)]
        track: Option<bool>,
        #[serde(default = "default_true")]
        word_diff: bool,
        #[serde(default)]
        preserve_vert_align: bool,
    },
    InsertAfter {
        #[serde(default)]
        para: Option<String>,
        #[serde(default)]
        anchor: Option<String>,
        text: String,
        #[serde(default)]
        plain: bool,
        #[serde(default)]
        track: Option<bool>,
        #[serde(default)]
        preserve_heading_props: bool,
    },
    InsertBefore {
        #[serde(default)]
        para: Option<String>,
        #[serde(default)]
        anchor: Option<String>,
        text: String,
        #[serde(default)]
        plain: bool,
        #[serde(default)]
        track: Option<bool>,
        #[serde(default)]
        preserve_heading_props: bool,
    },
    DeletePara {
        #[serde(default)]
        para: Option<String>,
        #[serde(default)]
        anchor: Option<String>,
        #[serde(default)]
        allow_citation_delete: bool,
        #[serde(default)]
        track: Option<bool>,
    },
    TableSetCell {
        table: usize,
        row: usize,
        col: usize,
        text: String,
        #[serde(default)]
        markup: bool,
        #[serde(default)]
        track: Option<bool>,
    },
    TableAppendRow {
        table: usize,
        cells: Vec<String>,
        #[serde(default)]
        markup: bool,
        #[serde(default)]
        track: Option<bool>,
    },
    Checkbox {
        label: String,
        checked: bool,
        #[serde(default)]
        track: Option<bool>,
    },
    AcceptAll {
        #[serde(default)]
        strip_comments: bool,
        #[serde(default)]
        part: Option<String>,
    },
    StripComments,
    UnlinkCitations {
        #[serde(default = "default_all_kinds")]
        kinds: String,
    },
    FormatText {
        #[serde(default)]
        all: bool,
        #[serde(default)]
        include_tables: bool,
        #[serde(default)]
        range: Option<String>,
        #[serde(default)]
        para: Option<String>,
        #[serde(default)]
        anchor: Option<String>,
        #[serde(default)]
        style: Option<String>,
        #[serde(default)]
        font: Option<String>,
        #[serde(default)]
        east_asia: Option<String>,
        #[serde(default)]
        size: Option<String>,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        bold: Option<bool>,
        #[serde(default)]
        italic: Option<bool>,
        #[serde(default)]
        clear_char_spacing: bool,
    },
    FormatPara {
        #[serde(default)]
        all: bool,
        #[serde(default)]
        include_tables: bool,
        #[serde(default)]
        range: Option<String>,
        #[serde(default)]
        para: Option<String>,
        #[serde(default)]
        anchor: Option<String>,
        #[serde(default)]
        style: Option<String>,
        #[serde(default)]
        align: Option<String>,
        #[serde(default)]
        line_spacing: Option<String>,
        #[serde(default, deserialize_with = "deserialize_opt_pt_value")]
        space_before: Option<f32>,
        #[serde(default, deserialize_with = "deserialize_opt_pt_value")]
        space_after: Option<f32>,
        #[serde(default)]
        first_line: Option<String>,
        #[serde(default)]
        hanging: Option<String>,
        #[serde(default)]
        set_style: Option<String>,
        #[serde(default)]
        suppress_line_numbers: Option<bool>,
    },
    FormatPage {
        #[serde(default)]
        paper: Option<String>,
        #[serde(default)]
        orientation: Option<String>,
        #[serde(default)]
        margin: Option<String>,
        #[serde(default)]
        line_numbers: Option<String>,
    },
    FormatPreset {
        preset: String,
    },
    CiteInject {
        #[serde(default)]
        para: Option<String>,
        #[serde(default)]
        anchor: Option<String>,
        #[serde(default)]
        after: Option<String>,
        #[serde(default)]
        keys: Vec<String>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        display: Option<String>,
        #[serde(default)]
        locator: Option<String>,
        #[serde(default)]
        locator_label: Option<String>,
        #[serde(default)]
        prefix: Option<String>,
        #[serde(default)]
        suffix: Option<String>,
        #[serde(default, alias = "suppress-author")]
        suppress_author: bool,
        #[serde(default)]
        item_specs: Option<serde_json::Value>,
        #[serde(default)]
        mode: Option<String>,
        #[serde(default)]
        db: Option<PathBuf>,
        #[serde(default)]
        bib: Option<PathBuf>,
        #[serde(default)]
        style: Option<String>,
        #[serde(default = "default_true")]
        superscript: bool,
        #[serde(default)]
        track: Option<bool>,
    },
    FigureReplace {
        figure: usize,
        image: PathBuf,
        #[serde(default)]
        width_cm: Option<f64>,
        #[serde(default)]
        height_cm: Option<f64>,
    },
    FigureInsert {
        image: PathBuf,
        #[serde(default)]
        para: Option<String>,
        #[serde(default)]
        anchor: Option<String>,
        #[serde(default)]
        width_cm: Option<f64>,
        #[serde(default)]
        height_cm: Option<f64>,
        #[serde(default)]
        caption: Option<String>,
        #[serde(default)]
        descr: Option<String>,
    },
    FigureRenumber {
        #[serde(default)]
        from: Option<usize>,
        #[serde(default)]
        delta: Option<isize>,
        #[serde(default)]
        map: Option<String>,
        #[serde(default)]
        track: Option<bool>,
    },
    FigureSync {
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        numbering: Option<String>,
        #[serde(default)]
        chapter: Option<String>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        track: Option<bool>,
    },
    FigureReorder {
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        order: Option<String>,
        #[serde(default)]
        delete: Option<String>,
        #[serde(default)]
        numbering: Option<String>,
        #[serde(default)]
        chapter: Option<String>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        track: Option<bool>,
    },
    CommentsAdd {
        #[serde(default)]
        para: Option<String>,
        #[serde(default)]
        anchor: Option<String>,
        #[serde(default)]
        target_text: Option<String>,
        text: String,
        #[serde(default)]
        initials: Option<String>,
        #[serde(default)]
        reply_to: Option<String>,
    },
    CommentsResolve {
        id: String,
        #[serde(default)]
        reopen: bool,
    },
    TableSync {
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        numbering: Option<String>,
        #[serde(default)]
        chapter: Option<String>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        track: Option<bool>,
    },
    TableReorder {
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        order: Option<String>,
        #[serde(default)]
        delete: Option<String>,
        #[serde(default)]
        numbering: Option<String>,
        #[serde(default)]
        chapter: Option<String>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        track: Option<bool>,
    },
    TableLink {
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        numbering: Option<String>,
        #[serde(default)]
        label: Option<String>,
    },
    TableStyle {
        #[serde(default)]
        table: usize,
        #[serde(default = "default_three_line")]
        preset: String,
    },
    TableInsertRow {
        #[serde(default)]
        table: usize,
        before_row: usize,
        cells: Vec<String>,
        #[serde(default)]
        markup: bool,
        #[serde(default)]
        track: Option<bool>,
    },
    TableDeleteRow {
        #[serde(default)]
        table: usize,
        row: usize,
        #[serde(default)]
        allow_citation_delete: bool,
        #[serde(default)]
        track: Option<bool>,
    },
    EqSync {
        #[serde(default)]
        numbering: Option<String>,
        #[serde(default)]
        track: Option<bool>,
    },
    EqLink {
        #[serde(default)]
        numbering: Option<String>,
    },
    ReviewAccept {
        #[serde(default)]
        ids: Vec<String>,
        #[serde(default)]
        author: Option<String>,
    },
    ReviewReject {
        #[serde(default)]
        ids: Vec<String>,
        #[serde(default)]
        author: Option<String>,
        #[serde(default)]
        all: bool,
    },
    FootnoteAdd {
        #[serde(default)]
        para: Option<String>,
        #[serde(default)]
        anchor: Option<String>,
        #[serde(default)]
        after: Option<String>,
        text: String,
        #[serde(default)]
        endnote: bool,
    },
    FootnoteDelete {
        id: u64,
        #[serde(default)]
        endnote: bool,
        #[serde(default)]
        allow_citation_delete: bool,
    },
    LinkAdd {
        #[serde(default)]
        para: Option<String>,
        #[serde(default)]
        anchor: Option<String>,
        target_text: String,
        url: String,
    },
    Sanitize {
        #[serde(default)]
        anonymize_authors: Option<String>,
        #[serde(default)]
        strip_rsids: bool,
    },
    CiteBibInit {
        #[serde(default)]
        after: Option<String>,
        #[serde(default)]
        style: Option<String>,
    },
    CiteEdit {
        field: String,
        #[serde(default)]
        append_keys: Vec<String>,
        #[serde(default)]
        remove_keys: Vec<String>,
        #[serde(default)]
        locator: Option<String>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        prefix: Option<String>,
        #[serde(default)]
        suffix: Option<String>,
        #[serde(default, alias = "suppress-author")]
        suppress_author: bool,
        #[serde(default)]
        item_specs: Option<serde_json::Value>,
        #[serde(default)]
        update_attrs: Option<serde_json::Value>,
        #[serde(default)]
        db: Option<PathBuf>,
        #[serde(default)]
        bib: Option<PathBuf>,
    },
    CiteSyncPreview {
        #[serde(default)]
        style_mode: Option<String>,
        #[serde(default)]
        with_bib: bool,
    },
    FormatPageBreak {
        after: String,
    },
    FormatLandscape {
        range: String,
    },
    FormatPageNum {
        #[serde(default)]
        section: usize,
        #[serde(default)]
        format: Option<String>,
        #[serde(default)]
        restart: Option<u32>,
        #[serde(default)]
        title_pg: Option<bool>,
    },
    FormatStyleSet {
        style_id: String,
        #[serde(default)]
        range: Option<String>,
        #[serde(default)]
        font: Option<String>,
        #[serde(default)]
        east_asia: Option<String>,
        #[serde(default)]
        size: Option<String>,
        #[serde(default)]
        bold: Option<bool>,
        #[serde(default)]
        italic: Option<bool>,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        align: Option<String>,
    },
    FormatClear {
        range: String,
    },
    FormatToc {
        #[serde(default = "default_toc_kind")]
        kind: String,
        #[serde(default)]
        after: Option<String>,
        #[serde(default)]
        title: Option<String>,
    },
    TableMerge {
        #[serde(default)]
        table: usize,
        r1: usize,
        c1: usize,
        r2: usize,
        c2: usize,
    },
    TableSplit {
        #[serde(default)]
        table: usize,
        row: usize,
        col: usize,
    },
    TableWidths {
        #[serde(default)]
        table: usize,
        widths: Vec<u32>,
        #[serde(default)]
        percent: bool,
    },
    TableProps {
        #[serde(default)]
        table: usize,
        #[serde(default, deserialize_with = "deserialize_opt_usize_list")]
        rows: Option<Vec<usize>>,
        #[serde(default, deserialize_with = "deserialize_opt_usize_list")]
        cols: Option<Vec<usize>>,
        #[serde(default)]
        tbl_header: Option<bool>,
        #[serde(default)]
        cant_split: Option<bool>,
        #[serde(default)]
        shading: Option<String>,
        #[serde(default)]
        v_align: Option<String>,
        #[serde(default)]
        h_align: Option<String>,
        #[serde(default)]
        preset: Option<String>,
        #[serde(default)]
        margin: Option<u32>,
        #[serde(default)]
        margin_top: Option<u32>,
        #[serde(default)]
        margin_bottom: Option<u32>,
        #[serde(default)]
        margin_left: Option<u32>,
        #[serde(default)]
        margin_right: Option<u32>,
        #[serde(default)]
        fit_text: Option<bool>,
    },
    ListAdd {
        #[serde(default = "default_bullet_kind")]
        kind: String,
        #[serde(default)]
        after: Option<String>,
        items: Vec<String>,
    },
    Split {
        out_dir: PathBuf,
        #[serde(default)]
        by: Option<String>,
        #[serde(default)]
        ranges: Option<String>,
        #[serde(default)]
        prefix: Option<String>,
        #[serde(default)]
        force: bool,
    },
    AppendMd {
        #[serde(default)]
        md: Option<String>,
        #[serde(default)]
        md_file: Option<PathBuf>,
        #[serde(default)]
        after: Option<String>,
        #[serde(default)]
        track: Option<bool>,
    },
    MetaSet {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        creator: Option<String>,
        #[serde(default)]
        subject: Option<String>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        keywords: Option<String>,
        #[serde(default)]
        category: Option<String>,
        #[serde(default)]
        last_modified_by: Option<String>,
        #[serde(default)]
        company: Option<String>,
        #[serde(default)]
        manager: Option<String>,
        #[serde(default)]
        custom: Option<serde_json::Value>,
    },
    HeaderFooterSet {
        #[serde(default)]
        section: usize,
        slot: String,
        #[serde(default = "default_hf_kind")]
        kind: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        align: Option<String>,
        #[serde(default)]
        page_num: bool,
        #[serde(default)]
        num_pages: bool,
        #[serde(default)]
        style_ref: Option<String>,
        #[serde(default)]
        title_pg: Option<bool>,
    },
}

fn default_hf_kind() -> String {
    "default".to_string()
}

fn default_true() -> bool {
    true
}

fn default_all_kinds() -> String {
    "all".to_string()
}

fn default_three_line() -> String {
    "three-line".to_string()
}

fn default_toc_kind() -> String {
    "toc".to_string()
}

fn default_bullet_kind() -> String {
    "bullet".to_string()
}

#[derive(Debug, Serialize)]
pub struct BatchSummary {
    pub ops_executed: usize,
    pub track_changes_enabled: bool,
    pub dry_run: bool,
    pub destination: Option<String>,
    pub raw_copied_entries: Option<usize>,
    pub rewritten_entries: Option<usize>,
    pub sha256_before: Option<String>,
    pub sha256_after: Option<String>,
    pub details: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<VertAlignWarning>,
}

fn parse_batch_script_bytes(bytes: &[u8]) -> Result<BatchScript, String> {
    let raw_script = wordx_span::decode_text_bytes_to_string(bytes)
        .map_err(|e| format!("failed decoding batch JSON: {e}"))?;
    serde_json::from_str(&raw_script).map_err(|e| format!("invalid batch JSON: {e}"))
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_batch(
    input: &Path,
    output: Option<&Path>,
    script_path: &Path,
    cli_track: Option<bool>,
    cli_author: &str,
    config_zotero_db: Option<&Path>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let script = if script_path == Path::new("-") {
        let mut bytes = Vec::new();
        std::io::stdin()
            .read_to_end(&mut bytes)
            .map_err(|e| format!("failed reading batch JSON from stdin: {e}"))?;
        parse_batch_script_bytes(&bytes)?
    } else {
        let raw_script = wordx_span::read_text_file_bom_aware(script_path)
            .map_err(|e| format!("failed reading {}: {e}", script_path.display()))?;
        serde_json::from_str(&raw_script).map_err(|e| format!("invalid batch JSON: {e}"))?
    };

    let summary = execute_batch_script(
        input,
        output,
        script,
        cli_track,
        cli_author,
        config_zotero_db,
        commit,
    )?;

    for line in crate::edit_cmds::format_vert_align_warning_lines(&summary.warnings) {
        eprintln!("{line}");
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if summary.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Executed {} batch op(s) (track_used={}): {}",
            summary.ops_executed,
            summary.track_changes_enabled,
            summary.details.join("; ")
        );
        if let Some(ref dest_str) = summary.destination {
            println!(
                "  -> Written atomically to {dest_str} (raw-copied {}, rewrote {})",
                summary.raw_copied_entries.unwrap_or(0),
                summary.rewritten_entries.unwrap_or(0)
            );
        }
    }

    Ok(())
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct BatchSessionStats {
    parse_count: usize,
    flush_count: usize,
    pkg_write_count: usize,
    non_doc_parse_count: usize,
}

/// Owns the active `word/document.xml` buffer, its cached [`DocumentIndex`],
/// pending disjoint [`PatchSet`], dirty-target sets, and monotonic Track Changes
/// `w:id` counter across a `wordx batch` execution.
struct BatchDocSession {
    doc_xml: Option<String>,
    index: Option<DocumentIndex>,
    pending_patches: PatchSet,
    dirty_paras: HashSet<usize>,
    dirty_tables: HashSet<usize>,
    tables_with_dirty_paras: HashSet<usize>,
    has_dirty_text_edits: bool,
    has_dirty_style_edits: bool,
    next_rev_id: u64,
    needs_math_ns: bool,
    synced_to_pkg: bool,
    stats: BatchSessionStats,
}

fn scope_has_anchor(scope: &ParaScope) -> bool {
    match scope {
        ParaScope::Single(sel) => matches!(sel, ParaSelector::Anchor(_)),
        ParaScope::List(sels) => sels.iter().any(|s| matches!(s, ParaSelector::Anchor(_))),
        ParaScope::All { .. } | ParaScope::Range(_, _) | ParaScope::Style(_) => false,
    }
}

fn table_has_ancestor(idx: &DocumentIndex, mut t_idx: usize, ancestor: usize) -> bool {
    let mut hops = 0usize;
    let limit = idx.tables.len();
    while hops <= limit {
        if t_idx == ancestor {
            return true;
        }
        match idx.tables.get(t_idx).and_then(|t| t.parent_table_idx) {
            Some(parent) => {
                t_idx = parent;
                hops += 1;
            }
            None => break,
        }
    }
    false
}

impl BatchDocSession {
    fn new() -> Self {
        Self {
            doc_xml: None,
            index: None,
            pending_patches: PatchSet::new(),
            dirty_paras: HashSet::new(),
            dirty_tables: HashSet::new(),
            tables_with_dirty_paras: HashSet::new(),
            has_dirty_text_edits: false,
            has_dirty_style_edits: false,
            next_rev_id: 0,
            needs_math_ns: false,
            synced_to_pkg: true,
            stats: BatchSessionStats::default(),
        }
    }

    fn has_dirty_targets(&self) -> bool {
        !self.dirty_paras.is_empty() || !self.dirty_tables.is_empty()
    }

    fn ensure_doc_xml(&mut self, pkg: &DocxPackage) -> Result<&str, String> {
        if self.doc_xml.is_none() {
            let xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            self.doc_xml = Some(xml);
            self.synced_to_pkg = true;
        }
        self.doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())
    }

    fn ensure_index(&mut self, pkg: &DocxPackage) -> Result<(&str, &DocumentIndex), String> {
        if self.doc_xml.is_none() {
            let xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            self.doc_xml = Some(xml);
            self.synced_to_pkg = true;
        }
        if self.index.is_none() {
            let xml = self
                .doc_xml
                .as_deref()
                .ok_or_else(|| "missing cached word/document.xml".to_string())?;
            let idx = DocumentIndex::parse(xml).map_err(|e| e.to_string())?;
            self.stats.parse_count += 1;
            self.next_rev_id = self
                .next_rev_id
                .max(idx.revision_stats.max_id.saturating_add(1));
            self.index = Some(idx);
        }
        let xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())?;
        let idx = self
            .index
            .as_ref()
            .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
        Ok((xml, idx))
    }

    fn para_conflicts(&self, idx: &DocumentIndex, p_idx: usize) -> bool {
        if self.dirty_paras.contains(&p_idx) {
            return true;
        }
        if let Some(mut t_idx) = idx.paragraphs.get(p_idx).and_then(|p| p.table_idx) {
            let mut hops = 0usize;
            let limit = idx.tables.len();
            while hops <= limit {
                if self.dirty_tables.contains(&t_idx) {
                    return true;
                }
                match idx.tables.get(t_idx).and_then(|t| t.parent_table_idx) {
                    Some(parent) => {
                        t_idx = parent;
                        hops += 1;
                    }
                    None => break,
                }
            }
        }
        false
    }

    fn table_conflicts(&self, idx: &DocumentIndex, t_idx: usize) -> bool {
        if self.dirty_tables.contains(&t_idx) || self.tables_with_dirty_paras.contains(&t_idx) {
            return true;
        }
        let mut cur = t_idx;
        let mut hops = 0usize;
        let limit = idx.tables.len();
        while hops <= limit {
            if self.dirty_tables.contains(&cur) {
                return true;
            }
            match idx.tables.get(cur).and_then(|t| t.parent_table_idx) {
                Some(parent) => {
                    cur = parent;
                    hops += 1;
                }
                None => break,
            }
        }
        self.dirty_tables
            .iter()
            .any(|&dt| table_has_ancestor(idx, dt, t_idx))
    }

    fn mark_para_dirty_in_sets(
        dirty_paras: &mut HashSet<usize>,
        tables_with_dirty_paras: &mut HashSet<usize>,
        idx: &DocumentIndex,
        p_idx: usize,
    ) {
        dirty_paras.insert(p_idx);
        if let Some(mut t_idx) = idx.paragraphs.get(p_idx).and_then(|p| p.table_idx) {
            let mut hops = 0usize;
            let limit = idx.tables.len();
            while hops <= limit {
                tables_with_dirty_paras.insert(t_idx);
                match idx.tables.get(t_idx).and_then(|t| t.parent_table_idx) {
                    Some(parent) => {
                        t_idx = parent;
                        hops += 1;
                    }
                    None => break,
                }
            }
        }
    }

    fn flush_patches(&mut self) -> Result<(), String> {
        if self.pending_patches.is_empty() {
            self.dirty_paras.clear();
            self.dirty_tables.clear();
            self.tables_with_dirty_paras.clear();
            self.has_dirty_text_edits = false;
            self.has_dirty_style_edits = false;
            self.needs_math_ns = false;
            return Ok(());
        }
        let doc_xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml during flush".to_string())?;
        let mut updated = self
            .pending_patches
            .apply(doc_xml)
            .map_err(|e| e.to_string())?;
        if self.needs_math_ns {
            updated =
                ensure_part_xmlns(&updated, "xmlns:m", OMML_NS_URI).map_err(|e| e.to_string())?;
        }
        self.doc_xml = Some(updated);
        self.index = None;
        self.pending_patches = PatchSet::new();
        self.dirty_paras.clear();
        self.dirty_tables.clear();
        self.tables_with_dirty_paras.clear();
        self.has_dirty_text_edits = false;
        self.has_dirty_style_edits = false;
        self.needs_math_ns = false;
        self.synced_to_pkg = false;
        self.stats.flush_count += 1;
        Ok(())
    }

    fn replace_doc_xml(&mut self, updated: String) {
        self.doc_xml = Some(updated);
        self.index = None;
        self.synced_to_pkg = false;
    }

    fn sync_to_package(&mut self, pkg: &mut DocxPackage) -> Result<(), String> {
        self.flush_patches()?;
        if !self.synced_to_pkg {
            if let Some(ref xml) = self.doc_xml {
                pkg.set_part_string("word/document.xml", xml);
                self.stats.pkg_write_count += 1;
            }
            self.synced_to_pkg = true;
        }
        Ok(())
    }

    fn invalidate_after_pkg_mutation(&mut self) {
        self.doc_xml = None;
        self.index = None;
        self.pending_patches = PatchSet::new();
        self.dirty_paras.clear();
        self.dirty_tables.clear();
        self.tables_with_dirty_paras.clear();
        self.has_dirty_text_edits = false;
        self.has_dirty_style_edits = false;
        self.next_rev_id = 0;
        self.needs_math_ns = false;
        self.synced_to_pkg = true;
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_replace_text(
        &mut self,
        pkg: &DocxPackage,
        selector: &ParaSelector,
        old: &str,
        new: &str,
        all: bool,
        opts: &ReplaceTextOptions,
    ) -> Result<ReplaceTextReport, String> {
        if !self.dirty_tables.is_empty()
            || (matches!(selector, ParaSelector::Anchor(_)) && self.has_dirty_targets())
        {
            self.flush_patches()?;
        }
        self.ensure_index(pkg)?;
        let needs_flush = {
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            let para = resolve_paragraph(idx, selector).map_err(|e| e.to_string())?;
            self.para_conflicts(idx, para.index)
        };
        if needs_flush {
            self.flush_patches()?;
            self.ensure_index(pkg)?;
        }
        let doc_xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())?;
        let idx = self
            .index
            .as_ref()
            .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
        let (rep, needs_math_ns) = edit_replace_text_into_patches(
            doc_xml,
            idx,
            selector,
            old,
            new,
            all,
            opts,
            &mut self.pending_patches,
            &mut self.next_rev_id,
        )
        .map_err(|e| e.to_string())?;
        self.needs_math_ns |= needs_math_ns;
        self.has_dirty_text_edits = true;
        Self::mark_para_dirty_in_sets(
            &mut self.dirty_paras,
            &mut self.tables_with_dirty_paras,
            idx,
            rep.base.para_idx,
        );
        Ok(rep)
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_table_set_cell(
        &mut self,
        pkg: &DocxPackage,
        table: usize,
        row: usize,
        col: usize,
        text: &str,
        opts: &EditOptions,
    ) -> Result<EditReport, String> {
        self.ensure_index(pkg)?;
        let needs_flush = {
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            self.table_conflicts(idx, table)
        };
        if needs_flush {
            self.flush_patches()?;
            self.ensure_index(pkg)?;
        }
        let doc_xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())?;
        let idx = self
            .index
            .as_ref()
            .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
        let (rep, needs_math_ns) = table_set_cell_into_patches(
            doc_xml,
            idx,
            table,
            row,
            col,
            text,
            opts,
            &mut self.pending_patches,
            &mut self.next_rev_id,
        )
        .map_err(|e| e.to_string())?;
        self.needs_math_ns |= needs_math_ns;
        self.has_dirty_text_edits = true;
        self.has_dirty_style_edits = true;
        self.dirty_tables.insert(table);
        Ok(rep)
    }

    fn apply_checkbox(
        &mut self,
        pkg: &DocxPackage,
        label: &str,
        checked: bool,
        opts: &EditOptions,
    ) -> Result<EditReport, String> {
        if self.has_dirty_text_edits || !self.dirty_tables.is_empty() {
            self.flush_patches()?;
        }
        self.ensure_index(pkg)?;
        let mut local_patches = PatchSet::new();
        let mut next_id = self.next_rev_id;
        let (rep, needs_math_ns, conflicts) = {
            let doc_xml = self
                .doc_xml
                .as_deref()
                .ok_or_else(|| "missing cached word/document.xml".to_string())?;
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            let (rep, needs_math_ns) = toggle_checkbox_into_patches(
                doc_xml,
                idx,
                label,
                checked,
                opts,
                &mut local_patches,
                &mut next_id,
            )
            .map_err(|e| e.to_string())?;
            let conflicts = self.para_conflicts(idx, rep.para_idx);
            (rep, needs_math_ns, conflicts)
        };
        if conflicts {
            self.flush_patches()?;
            self.ensure_index(pkg)?;
            let doc_xml = self
                .doc_xml
                .as_deref()
                .ok_or_else(|| "missing cached word/document.xml".to_string())?;
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            let (rep, needs_math_ns) = toggle_checkbox_into_patches(
                doc_xml,
                idx,
                label,
                checked,
                opts,
                &mut self.pending_patches,
                &mut self.next_rev_id,
            )
            .map_err(|e| e.to_string())?;
            self.needs_math_ns |= needs_math_ns;
            if rep.replacements > 0 {
                Self::mark_para_dirty_in_sets(
                    &mut self.dirty_paras,
                    &mut self.tables_with_dirty_paras,
                    idx,
                    rep.para_idx,
                );
            }
            return Ok(rep);
        }
        self.pending_patches.extend(local_patches);
        self.next_rev_id = next_id;
        self.needs_math_ns |= needs_math_ns;
        if rep.replacements > 0 {
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            Self::mark_para_dirty_in_sets(
                &mut self.dirty_paras,
                &mut self.tables_with_dirty_paras,
                idx,
                rep.para_idx,
            );
        }
        Ok(rep)
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_format_text(
        &mut self,
        pkg: &DocxPackage,
        all: bool,
        include_tables: bool,
        range: Option<&str>,
        para: Option<&str>,
        anchor: Option<&str>,
        style: Option<&str>,
        spec: &TextFormatSpec,
    ) -> Result<FormatReport, String> {
        if !self.dirty_tables.is_empty() {
            self.flush_patches()?;
        }
        self.ensure_index(pkg)?;
        let scope = {
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            build_para_scope(
                idx.paragraphs.len(),
                all,
                include_tables,
                range,
                para,
                anchor,
                style,
            )?
        };
        if (scope_has_anchor(&scope) && self.has_dirty_targets())
            || (matches!(scope, ParaScope::Style(_)) && self.has_dirty_style_edits)
        {
            self.flush_patches()?;
            self.ensure_index(pkg)?;
        }
        let mut target_indices = {
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            resolve_scope(idx, &scope).map_err(|e| e.to_string())?
        };
        let needs_flush = {
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            target_indices
                .iter()
                .any(|&p_idx| self.para_conflicts(idx, p_idx))
        };
        if needs_flush {
            self.flush_patches()?;
            self.ensure_index(pkg)?;
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            target_indices = resolve_scope(idx, &scope).map_err(|e| e.to_string())?;
        }
        let doc_xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())?;
        let idx = self
            .index
            .as_ref()
            .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
        let (rep, modified_paras) = format_text_into_patches(
            doc_xml,
            idx,
            &target_indices,
            spec,
            &mut self.pending_patches,
        )
        .map_err(|e| e.to_string())?;
        for p_idx in modified_paras {
            Self::mark_para_dirty_in_sets(
                &mut self.dirty_paras,
                &mut self.tables_with_dirty_paras,
                idx,
                p_idx,
            );
        }
        Ok(rep)
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_format_para(
        &mut self,
        pkg: &DocxPackage,
        all: bool,
        include_tables: bool,
        range: Option<&str>,
        para: Option<&str>,
        anchor: Option<&str>,
        style: Option<&str>,
        spec: &ParaFormatSpec,
    ) -> Result<FormatReport, String> {
        if !self.dirty_tables.is_empty() {
            self.flush_patches()?;
        }
        self.ensure_index(pkg)?;
        let scope = {
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            build_para_scope(
                idx.paragraphs.len(),
                all,
                include_tables,
                range,
                para,
                anchor,
                style,
            )?
        };
        if (scope_has_anchor(&scope) && self.has_dirty_targets())
            || (matches!(scope, ParaScope::Style(_)) && self.has_dirty_style_edits)
        {
            self.flush_patches()?;
            self.ensure_index(pkg)?;
        }
        let mut target_indices = {
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            resolve_scope(idx, &scope).map_err(|e| e.to_string())?
        };
        let needs_flush = {
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            target_indices
                .iter()
                .any(|&p_idx| self.para_conflicts(idx, p_idx))
        };
        if needs_flush {
            self.flush_patches()?;
            self.ensure_index(pkg)?;
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            target_indices = resolve_scope(idx, &scope).map_err(|e| e.to_string())?;
        }
        let doc_xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())?;
        let idx = self
            .index
            .as_ref()
            .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
        let (rep, modified_paras) = format_para_into_patches(
            doc_xml,
            idx,
            &target_indices,
            spec,
            &mut self.pending_patches,
        )
        .map_err(|e| e.to_string())?;
        if spec.set_style.is_some() && !modified_paras.is_empty() {
            self.has_dirty_style_edits = true;
        }
        for p_idx in modified_paras {
            Self::mark_para_dirty_in_sets(
                &mut self.dirty_paras,
                &mut self.tables_with_dirty_paras,
                idx,
                p_idx,
            );
        }
        Ok(rep)
    }
}

#[allow(clippy::too_many_arguments)]
pub fn execute_batch_script(
    input: &Path,
    output: Option<&Path>,
    script: BatchScript,
    cli_track: Option<bool>,
    cli_author: &str,
    config_zotero_db: Option<&Path>,
    commit: CommitOptions,
) -> Result<BatchSummary, String> {
    let (summary, _stats) = execute_batch_script_with_stats(
        input,
        output,
        script,
        cli_track,
        cli_author,
        config_zotero_db,
        commit,
    )?;
    Ok(summary)
}

#[allow(clippy::too_many_arguments)]
fn execute_batch_script_with_stats(
    input: &Path,
    output: Option<&Path>,
    script: BatchScript,
    cli_track: Option<bool>,
    cli_author: &str,
    config_zotero_db: Option<&Path>,
    commit: CommitOptions,
) -> Result<(BatchSummary, BatchSessionStats), String> {
    let default_track = cli_track.or(script.track_changes).unwrap_or(false);
    let author = script.author.unwrap_or_else(|| cli_author.to_string());
    let dest = output.unwrap_or(input);

    if let Some(ref expected) = commit.expected_sha256 {
        let expected_norm = expected.trim().to_ascii_lowercase();
        let actual = if dest.exists() {
            sha256_file_hex(dest).map_err(|e| e.to_string())?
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

    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let mut track_used = false;
    let mut details = Vec::with_capacity(script.ops.len());
    let mut warnings: Vec<VertAlignWarning> = Vec::new();
    let mut session = BatchDocSession::new();
    let mut pending_splits: Vec<(usize, PreparedSplit)> = Vec::new();
    let mut planned_split_paths: BTreeSet<PathBuf> = BTreeSet::new();

    for (step_idx, op) in script.ops.into_iter().enumerate() {
        match op {
            BatchOp::ReplaceText {
                part,
                para,
                anchor,
                old,
                new,
                all,
                plain,
                track,
                word_diff,
                preserve_vert_align,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                let part_path = resolve_part_path(part.as_deref());
                let selector = ParaSelector::from_args(para.as_deref(), anchor.as_deref())
                    .map_err(|e| format!("op[{step_idx}] replace_text: {e}"))?;
                let opts = ReplaceTextOptions {
                    base: EditOptions {
                        track_changes: use_track,
                        author: author.clone(),
                        date_iso: None,
                        mode: if plain {
                            RichMode::Plain
                        } else {
                            RichMode::Markup
                        },
                        allow_citation_delete: false,
                        word_diff,
                        preserve_heading_props: false,
                    },
                    include_sdt: false,
                    preserve_vert_align,
                };
                let rep = if part_path == "word/document.xml" {
                    session
                        .apply_replace_text(&pkg, &selector, &old, &new, all, &opts)
                        .map_err(|e| format!("op[{step_idx}] replace_text: {e}"))?
                } else {
                    let px = pkg
                        .read_part_string(&part_path)
                        .map_err(|e| format!("op[{step_idx}] replace_text: {e}"))?;
                    let pidx = DocumentIndex::parse(&px)
                        .map_err(|e| format!("op[{step_idx}] replace_text: {e}"))?;
                    session.stats.non_doc_parse_count += 1;
                    let (updated, rep) =
                        edit_replace_text_detailed(&px, &pidx, &selector, &old, &new, all, &opts)
                            .map_err(|e| format!("op[{step_idx}] replace_text: {e}"))?;
                    pkg.set_part_string(&part_path, &updated);
                    rep
                };
                warnings.extend(rep.warnings);
                details.push(format!(
                    "replace_text ({part_path}) p{}: {} replacement(s)",
                    rep.base.para_idx, rep.base.replacements
                ));
            }
            BatchOp::InsertAfter {
                para,
                anchor,
                text,
                plain,
                track,
                preserve_heading_props,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                let selector = ParaSelector::from_args(para.as_deref(), anchor.as_deref())
                    .map_err(|e| format!("op[{step_idx}] insert_after: {e}"))?;
                let opts = EditOptions {
                    track_changes: use_track,
                    author: author.clone(),
                    date_iso: None,
                    mode: if plain {
                        RichMode::Plain
                    } else {
                        RichMode::Markup
                    },
                    allow_citation_delete: false,
                    word_diff: true,
                    preserve_heading_props,
                };
                session
                    .flush_patches()
                    .map_err(|e| format!("op[{step_idx}] insert_after: {e}"))?;
                let (doc_xml, idx) = session
                    .ensure_index(&pkg)
                    .map_err(|e| format!("op[{step_idx}] insert_after: {e}"))?;
                let (updated, rep) =
                    edit_insert_paragraph(doc_xml, idx, &selector, false, &text, &opts)
                        .map_err(|e| format!("op[{step_idx}] insert_after: {e}"))?;
                session.replace_doc_xml(updated);
                details.push(format!("insert_after p{}", rep.para_idx));
            }
            BatchOp::InsertBefore {
                para,
                anchor,
                text,
                plain,
                track,
                preserve_heading_props,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                let selector = ParaSelector::from_args(para.as_deref(), anchor.as_deref())
                    .map_err(|e| format!("op[{step_idx}] insert_before: {e}"))?;
                let opts = EditOptions {
                    track_changes: use_track,
                    author: author.clone(),
                    date_iso: None,
                    mode: if plain {
                        RichMode::Plain
                    } else {
                        RichMode::Markup
                    },
                    allow_citation_delete: false,
                    word_diff: true,
                    preserve_heading_props,
                };
                session
                    .flush_patches()
                    .map_err(|e| format!("op[{step_idx}] insert_before: {e}"))?;
                let (doc_xml, idx) = session
                    .ensure_index(&pkg)
                    .map_err(|e| format!("op[{step_idx}] insert_before: {e}"))?;
                let (updated, rep) =
                    edit_insert_paragraph(doc_xml, idx, &selector, true, &text, &opts)
                        .map_err(|e| format!("op[{step_idx}] insert_before: {e}"))?;
                session.replace_doc_xml(updated);
                details.push(format!("insert_before p{}", rep.para_idx));
            }
            BatchOp::DeletePara {
                para,
                anchor,
                allow_citation_delete,
                track,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                let selector = ParaSelector::from_args(para.as_deref(), anchor.as_deref())
                    .map_err(|e| format!("op[{step_idx}] delete_para: {e}"))?;
                let opts = EditOptions {
                    track_changes: use_track,
                    author: author.clone(),
                    date_iso: None,
                    mode: RichMode::Plain,
                    allow_citation_delete,
                    word_diff: true,
                    preserve_heading_props: false,
                };
                session
                    .flush_patches()
                    .map_err(|e| format!("op[{step_idx}] delete_para: {e}"))?;
                let (doc_xml, idx) = session
                    .ensure_index(&pkg)
                    .map_err(|e| format!("op[{step_idx}] delete_para: {e}"))?;
                let (updated, rep) = edit_delete_paragraph(doc_xml, idx, &selector, &opts)
                    .map_err(|e| format!("op[{step_idx}] delete_para: {e}"))?;
                session.replace_doc_xml(updated);
                details.push(format!("delete_para p{}", rep.para_idx));
            }
            BatchOp::TableSetCell {
                table,
                row,
                col,
                text,
                markup,
                track,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                let opts = EditOptions {
                    track_changes: use_track,
                    author: author.clone(),
                    date_iso: None,
                    mode: if markup {
                        RichMode::Markup
                    } else {
                        RichMode::Plain
                    },
                    allow_citation_delete: false,
                    word_diff: true,
                    preserve_heading_props: false,
                };
                session
                    .apply_table_set_cell(&pkg, table, row, col, &text, &opts)
                    .map_err(|e| format!("op[{step_idx}] table_set_cell: {e}"))?;
                details.push(format!("table_set_cell t{table} ({row},{col})"));
            }
            BatchOp::TableAppendRow {
                table,
                cells,
                markup,
                track,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                let opts = EditOptions {
                    track_changes: use_track,
                    author: author.clone(),
                    date_iso: None,
                    mode: if markup {
                        RichMode::Markup
                    } else {
                        RichMode::Plain
                    },
                    allow_citation_delete: false,
                    word_diff: true,
                    preserve_heading_props: false,
                };
                session
                    .flush_patches()
                    .map_err(|e| format!("op[{step_idx}] table_append_row: {e}"))?;
                let (doc_xml, idx) = session
                    .ensure_index(&pkg)
                    .map_err(|e| format!("op[{step_idx}] table_append_row: {e}"))?;
                let (updated, _) = table_append_row(doc_xml, idx, table, &cells, &opts)
                    .map_err(|e| format!("op[{step_idx}] table_append_row: {e}"))?;
                session.replace_doc_xml(updated);
                details.push(format!("table_append_row t{table} ({} cells)", cells.len()));
            }
            BatchOp::Checkbox {
                label,
                checked,
                track,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                let opts = EditOptions {
                    track_changes: use_track,
                    author: author.clone(),
                    date_iso: None,
                    mode: RichMode::Plain,
                    allow_citation_delete: false,
                    word_diff: true,
                    preserve_heading_props: false,
                };
                let rep = session
                    .apply_checkbox(&pkg, &label, checked, &opts)
                    .map_err(|e| format!("op[{step_idx}] checkbox: {e}"))?;
                details.push(format!("checkbox '{label}'={checked} (p{})", rep.para_idx));
            }
            BatchOp::AcceptAll {
                strip_comments,
                part,
            } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] accept_all: {e}"))?;
                let rep = crate::review_cmds::apply_review_accept_all_with_part(
                    &mut pkg,
                    strip_comments,
                    part.as_deref(),
                )
                .map_err(|e| format!("op[{step_idx}] accept_all: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "accept_all (ins={}, del={}, comments={})",
                    rep.ins_unwrapped, rep.del_removed, rep.comments_stripped
                ));
            }
            BatchOp::StripComments => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] strip_comments: {e}"))?;
                let c_cnt = strip_comments_from_package(&mut pkg)?;
                session.invalidate_after_pkg_mutation();
                details.push(format!("strip_comments ({c_cnt} markers)"));
            }
            BatchOp::UnlinkCitations { kinds } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] unlink_citations: {e}"))?;
                let scope = parse_unlink_scope(&kinds)?;
                let rep = apply_cite_unlink(&mut pkg, scope)
                    .map_err(|e| format!("op[{step_idx}] unlink_citations: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "unlink_citations (fields={}, sdt={}, bookmarks={}, prefs={})",
                    rep.fields_unlinked,
                    rep.sdt_unlinked,
                    rep.bookmarks_unlinked,
                    rep.prefs_removed
                ));
            }
            BatchOp::FormatText {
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
                clear_char_spacing,
            } => {
                let spec = TextFormatSpec {
                    font,
                    east_asia,
                    size_pt: size
                        .as_deref()
                        .map(parse_font_size_pt)
                        .transpose()
                        .map_err(|e| format!("op[{step_idx}] format_text: {e}"))?,
                    color: color
                        .as_deref()
                        .map(normalize_color)
                        .transpose()
                        .map_err(|e| format!("op[{step_idx}] format_text: {e}"))?,
                    bold,
                    italic,
                    clear_char_spacing,
                    ..Default::default()
                };
                let rep = session
                    .apply_format_text(
                        &pkg,
                        all,
                        include_tables,
                        range.as_deref(),
                        para.as_deref(),
                        anchor.as_deref(),
                        style.as_deref(),
                        &spec,
                    )
                    .map_err(|e| format!("op[{step_idx}] format_text: {e}"))?;
                details.push(format!("format_text ({} runs)", rep.items_updated));
            }
            BatchOp::FormatPara {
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
                set_style,
                suppress_line_numbers,
            } => {
                let spec = ParaFormatSpec {
                    align: align
                        .as_deref()
                        .map(AlignKind::parse)
                        .transpose()
                        .map_err(|e| format!("op[{step_idx}] format_para: {e}"))?,
                    line_spacing: line_spacing
                        .as_deref()
                        .map(LineSpacingSpec::parse)
                        .transpose()
                        .map_err(|e| format!("op[{step_idx}] format_para: {e}"))?,
                    space_before_pt: space_before,
                    space_after_pt: space_after,
                    first_line: first_line
                        .as_deref()
                        .map(IndentSpec::parse)
                        .transpose()
                        .map_err(|e| format!("op[{step_idx}] format_para: {e}"))?,
                    hanging: hanging
                        .as_deref()
                        .map(IndentSpec::parse)
                        .transpose()
                        .map_err(|e| format!("op[{step_idx}] format_para: {e}"))?,
                    set_style,
                    suppress_line_numbers,
                    ..Default::default()
                };
                let rep = session
                    .apply_format_para(
                        &pkg,
                        all,
                        include_tables,
                        range.as_deref(),
                        para.as_deref(),
                        anchor.as_deref(),
                        style.as_deref(),
                        &spec,
                    )
                    .map_err(|e| format!("op[{step_idx}] format_para: {e}"))?;
                details.push(format!("format_para ({} paras)", rep.items_updated));
            }
            BatchOp::FormatPage {
                paper,
                orientation,
                margin,
                line_numbers,
            } => {
                let m = margin
                    .as_deref()
                    .map(parse_length_twips)
                    .transpose()
                    .map_err(|e| format!("op[{step_idx}] format_page: {e}"))?;
                let spec = PageLayoutSpec {
                    paper: paper
                        .as_deref()
                        .map(PaperKind::parse)
                        .transpose()
                        .map_err(|e| format!("op[{step_idx}] format_page: {e}"))?,
                    orientation: orientation
                        .as_deref()
                        .map(OrientationKind::parse)
                        .transpose()
                        .map_err(|e| format!("op[{step_idx}] format_page: {e}"))?,
                    margin_top: m,
                    margin_bottom: m,
                    margin_left: m,
                    margin_right: m,
                    line_numbers: line_numbers
                        .as_deref()
                        .map(LineNumberMode::parse)
                        .transpose()
                        .map_err(|e| format!("op[{step_idx}] format_page: {e}"))?,
                    ..Default::default()
                };
                session
                    .flush_patches()
                    .map_err(|e| format!("op[{step_idx}] format_page: {e}"))?;
                let doc_xml = session
                    .ensure_doc_xml(&pkg)
                    .map_err(|e| format!("op[{step_idx}] format_page: {e}"))?;
                let (updated, rep) = format_page(doc_xml, &spec)
                    .map_err(|e| format!("op[{step_idx}] format_page: {e}"))?;
                session.replace_doc_xml(updated);
                details.push(format!("format_page ({} sections)", rep.items_updated));
            }
            BatchOp::FormatPreset { preset } => {
                let p = FormatPreset::parse(&preset)
                    .map_err(|e| format!("op[{step_idx}] format_preset: {e}"))?;
                session
                    .flush_patches()
                    .map_err(|e| format!("op[{step_idx}] format_preset: {e}"))?;
                let doc_xml = session
                    .ensure_doc_xml(&pkg)
                    .map_err(|e| format!("op[{step_idx}] format_preset: {e}"))?;
                let (updated, rep) = format_preset(doc_xml, p)
                    .map_err(|e| format!("op[{step_idx}] format_preset: {e}"))?;
                session.replace_doc_xml(updated);
                details.push(format!(
                    "format_preset {preset} ({} updates)",
                    rep.items_updated
                ));
            }
            BatchOp::CiteInject {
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
                style,
                superscript,
                track,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                let parsed_mode = match mode.as_deref() {
                    Some(m) => parse_citation_mode(m)
                        .map_err(|e| format!("op[{step_idx}] cite_inject: {e}"))?,
                    None => wordx_cite::CitationInsertMode::Live,
                };
                let (display_override, eff_loc_label) = resolve_inject_display_and_locator_label(
                    display.as_deref(),
                    label.as_deref(),
                    locator.as_deref(),
                    locator_label.as_deref(),
                );
                let item_specs_str = item_specs.as_ref().and_then(|v| match v {
                    serde_json::Value::String(s) => Some(s.clone()),
                    other => serde_json::to_string(other).ok(),
                });
                let (eff_keys, specs) = build_inject_item_specs(
                    &keys,
                    locator.as_deref(),
                    eff_loc_label.as_deref(),
                    prefix.as_deref(),
                    suffix.as_deref(),
                    suppress_author,
                    item_specs_str.as_deref(),
                )
                .map_err(|e| format!("op[{step_idx}] cite_inject: {e}"))?;
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] cite_inject: {e}"))?;
                let rep = apply_cite_inject_with_specs(
                    &mut pkg,
                    para.as_deref(),
                    anchor.as_deref(),
                    after.as_deref(),
                    &eff_keys,
                    display_override.as_deref(),
                    &specs,
                    parsed_mode,
                    db.as_deref(),
                    config_zotero_db,
                    bib.as_deref(),
                    style.as_deref(),
                    superscript,
                    use_track,
                    &author,
                )
                .map_err(|e| format!("op[{step_idx}] cite_inject: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "cite_inject p{}: [{}]",
                    rep.para_index,
                    rep.keys.join(",")
                ));
            }
            BatchOp::FigureReplace {
                figure,
                image,
                width_cm,
                height_cm,
            } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] figure_replace: {e}"))?;
                let rep = apply_figure_replace(&mut pkg, figure, &image, width_cm, height_cm)
                    .map_err(|e| format!("op[{step_idx}] figure_replace: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "figure_replace fig{} -> {}",
                    rep.figure_index, rep.media_path
                ));
            }
            BatchOp::FigureInsert {
                image,
                para,
                anchor,
                width_cm,
                height_cm,
                caption,
                descr,
            } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] figure_insert: {e}"))?;
                let rep = apply_figure_insert(
                    &mut pkg,
                    &image,
                    para.as_deref(),
                    anchor.as_deref(),
                    width_cm,
                    height_cm,
                    caption.as_deref(),
                    descr.as_deref(),
                )
                .map_err(|e| format!("op[{step_idx}] figure_insert: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "figure_insert p{} -> {}",
                    rep.para_index, rep.media_path
                ));
            }
            BatchOp::FigureRenumber {
                from,
                delta,
                map,
                track,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                let rule = parse_renumber_rule(from, delta, map.as_deref())
                    .map_err(|e| format!("op[{step_idx}] figure_renumber: {e}"))?;
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] figure_renumber: {e}"))?;
                let rep = apply_figure_renumber(&mut pkg, &rule, use_track, &author)
                    .map_err(|e| format!("op[{step_idx}] figure_renumber: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "figure_renumber ({} replacements)",
                    rep.replacements
                ));
            }
            BatchOp::FigureSync {
                scope,
                numbering,
                chapter,
                label,
                track,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] figure_sync: {e}"))?;
                let rep = apply_figure_sync(
                    &mut pkg,
                    scope.as_deref().unwrap_or("main"),
                    numbering.as_deref(),
                    chapter.as_deref(),
                    label.as_deref(),
                    use_track,
                    &author,
                )
                .map_err(|e| format!("op[{step_idx}] figure_sync: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "figure_sync ({} figures, {} replacements, {} dangling)",
                    rep.figures_detected,
                    rep.replacements,
                    rep.dangling_refs.len()
                ));
            }
            BatchOp::FigureReorder {
                scope,
                order,
                delete,
                numbering,
                chapter,
                label,
                track,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] figure_reorder: {e}"))?;
                let rep = apply_figure_reorder(
                    &mut pkg,
                    &XrefReorderOptions {
                        scope: scope.as_deref().unwrap_or("main"),
                        order_spec: order.as_deref(),
                        delete_spec: delete.as_deref(),
                        numbering: numbering.as_deref(),
                        chapter: chapter.as_deref(),
                        custom_label: label.as_deref(),
                        track: use_track,
                        author: &author,
                    },
                )
                .map_err(|e| format!("op[{step_idx}] figure_reorder: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "figure_reorder (deleted={:?}, remaining={}, sync={})",
                    rep.deleted_labels, rep.sync.figures_detected, rep.sync.replacements
                ));
            }
            BatchOp::CommentsAdd {
                para,
                anchor,
                target_text,
                text,
                initials,
                reply_to,
            } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] comments_add: {e}"))?;
                let rep = apply_comments_add(
                    &mut pkg,
                    para.as_deref(),
                    anchor.as_deref(),
                    target_text.as_deref(),
                    &text,
                    &author,
                    initials.as_deref(),
                    reply_to.as_deref(),
                )
                .map_err(|e| format!("op[{step_idx}] comments_add: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "comments_add #{} on p{}",
                    rep.comment_id, rep.para_idx
                ));
            }
            BatchOp::CommentsResolve { id, reopen } => {
                let changed = apply_comments_resolve(&mut pkg, &id, !reopen)
                    .map_err(|e| format!("op[{step_idx}] comments_resolve: {e}"))?;
                details.push(format!(
                    "comments_resolve #{id} done={} (changed={changed})",
                    !reopen
                ));
            }
            BatchOp::TableSync {
                scope,
                numbering,
                chapter,
                label,
                track,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] table_sync: {e}"))?;
                let rep = apply_table_sync(
                    &mut pkg,
                    scope.as_deref().unwrap_or("main"),
                    numbering.as_deref(),
                    chapter.as_deref(),
                    label.as_deref(),
                    use_track,
                    &author,
                )
                .map_err(|e| format!("op[{step_idx}] table_sync: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "table_sync ({} tables, {} replacements)",
                    rep.tables_detected, rep.replacements
                ));
            }
            BatchOp::TableReorder {
                scope,
                order,
                delete,
                numbering,
                chapter,
                label,
                track,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] table_reorder: {e}"))?;
                let rep = apply_table_reorder(
                    &mut pkg,
                    &XrefReorderOptions {
                        scope: scope.as_deref().unwrap_or("main"),
                        order_spec: order.as_deref(),
                        delete_spec: delete.as_deref(),
                        numbering: numbering.as_deref(),
                        chapter: chapter.as_deref(),
                        custom_label: label.as_deref(),
                        track: use_track,
                        author: &author,
                    },
                )
                .map_err(|e| format!("op[{step_idx}] table_reorder: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "table_reorder (deleted={:?}, remaining={}, sync={})",
                    rep.deleted_labels, rep.sync.tables_detected, rep.sync.replacements
                ));
            }
            BatchOp::TableLink {
                scope,
                numbering,
                label,
            } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] table_link: {e}"))?;
                let rep = apply_table_link(
                    &mut pkg,
                    scope.as_deref().unwrap_or("main"),
                    numbering.as_deref(),
                    label.as_deref(),
                )
                .map_err(|e| format!("op[{step_idx}] table_link: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "table_link (captions={}, refs={})",
                    rep.captions_linked, rep.prose_refs_linked
                ));
            }
            BatchOp::TableStyle { table, preset } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] table_style: {e}"))?;
                let rep = apply_table_style(&mut pkg, table, &preset)
                    .map_err(|e| format!("op[{step_idx}] table_style: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "table_style t{table} {preset} ({} cells)",
                    rep.replacements
                ));
            }
            BatchOp::TableInsertRow {
                table,
                before_row,
                cells,
                markup,
                track,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] table_insert_row: {e}"))?;
                let rep = apply_table_insert_row(
                    &mut pkg, table, before_row, &cells, markup, use_track, &author,
                )
                .map_err(|e| format!("op[{step_idx}] table_insert_row: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "table_insert_row t{table} before={before_row} ({} cells)",
                    rep.replacements
                ));
            }
            BatchOp::TableDeleteRow {
                table,
                row,
                allow_citation_delete,
                track,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] table_delete_row: {e}"))?;
                crate::table_cmds::apply_table_delete_row_tracked(
                    &mut pkg,
                    table,
                    row,
                    allow_citation_delete,
                    use_track,
                    &author,
                )
                .map_err(|e| format!("op[{step_idx}] table_delete_row: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!("table_delete_row t{table} row={row}"));
            }
            BatchOp::EqSync { numbering, track } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] eq_sync: {e}"))?;
                let rep = apply_eq_sync(&mut pkg, numbering.as_deref(), use_track, &author)
                    .map_err(|e| format!("op[{step_idx}] eq_sync: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "eq_sync ({} eqs, {} replacements)",
                    rep.equations_detected, rep.replacements
                ));
            }
            BatchOp::EqLink { numbering } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] eq_link: {e}"))?;
                let rep = apply_eq_link(&mut pkg, numbering.as_deref())
                    .map_err(|e| format!("op[{step_idx}] eq_link: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "eq_link (eqs={}, refs={})",
                    rep.equations_linked, rep.prose_refs_linked
                ));
            }
            BatchOp::ReviewAccept { ids, author } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] review_accept: {e}"))?;
                let rep = apply_review_accept(&mut pkg, ids, author)
                    .map_err(|e| format!("op[{step_idx}] review_accept: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "review_accept (ins={}, del={})",
                    rep.ins_unwrapped, rep.del_removed
                ));
            }
            BatchOp::ReviewReject { ids, author, all } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] review_reject: {e}"))?;
                let rep = apply_review_reject(&mut pkg, ids, author, all)
                    .map_err(|e| format!("op[{step_idx}] review_reject: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "review_reject (ins_removed={}, del_restored={})",
                    rep.ins_removed, rep.del_restored
                ));
            }
            BatchOp::FootnoteAdd {
                para,
                anchor,
                after,
                text,
                endnote,
            } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] footnote_add: {e}"))?;
                let rep = apply_footnote_add(
                    &mut pkg,
                    para.as_deref(),
                    anchor.as_deref(),
                    after.as_deref(),
                    &text,
                    endnote,
                )
                .map_err(|e| format!("op[{step_idx}] footnote_add: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "footnote_add #{} (endnote={endnote}, p{})",
                    rep.id, rep.para_idx
                ));
            }
            BatchOp::FootnoteDelete {
                id,
                endnote,
                allow_citation_delete,
            } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] footnote_delete: {e}"))?;
                apply_footnote_delete_with_opts(&mut pkg, id, endnote, allow_citation_delete)
                    .map_err(|e| format!("op[{step_idx}] footnote_delete: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!("footnote_delete #{id} (endnote={endnote})"));
            }
            BatchOp::LinkAdd {
                para,
                anchor,
                target_text,
                url,
            } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] link_add: {e}"))?;
                let rep = apply_link_add(
                    &mut pkg,
                    para.as_deref(),
                    anchor.as_deref(),
                    &target_text,
                    &url,
                )
                .map_err(|e| format!("op[{step_idx}] link_add: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!("link_add {} -> {}", rep.r_id, rep.url));
            }
            BatchOp::Sanitize {
                anonymize_authors,
                strip_rsids,
            } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] sanitize: {e}"))?;
                let rep = apply_sanitize(&mut pkg, anonymize_authors.as_deref(), strip_rsids)
                    .map_err(|e| format!("op[{step_idx}] sanitize: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "sanitize (authors={}, rsids={})",
                    rep.authors_anonymized, rep.rsids_removed
                ));
            }
            BatchOp::CiteBibInit { after, style } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] cite_bib_init: {e}"))?;
                let rep = apply_cite_bib_init(&mut pkg, after.as_deref(), style.as_deref())
                    .map_err(|e| format!("op[{step_idx}] cite_bib_init: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!("cite_bib_init p{}", rep.para_index));
            }
            BatchOp::CiteEdit {
                field,
                append_keys,
                remove_keys,
                locator,
                label,
                prefix,
                suffix,
                suppress_author,
                item_specs,
                update_attrs,
                db,
                bib,
            } => {
                let item_specs_str = item_specs.as_ref().and_then(|v| match v {
                    serde_json::Value::String(s) => Some(s.clone()),
                    other => serde_json::to_string(other).ok(),
                });
                let update_attrs_str = update_attrs.as_ref().and_then(|v| match v {
                    serde_json::Value::String(s) => Some(s.clone()),
                    other => serde_json::to_string(other).ok(),
                });
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] cite_edit: {e}"))?;
                let rep = apply_cite_edit_with_specs(
                    &mut pkg,
                    &field,
                    &append_keys,
                    &remove_keys,
                    locator.as_deref(),
                    label.as_deref(),
                    prefix.as_deref(),
                    suffix.as_deref(),
                    suppress_author,
                    item_specs_str.as_deref(),
                    update_attrs_str.as_deref(),
                    db.as_deref(),
                    config_zotero_db,
                    bib.as_deref(),
                )
                .map_err(|e| format!("op[{step_idx}] cite_edit: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "cite_edit #{} ({:?})",
                    rep.field_index, rep.item_keys
                ));
            }
            BatchOp::CiteSyncPreview {
                style_mode,
                with_bib,
            } => {
                let mode = parse_preview_cite_style(style_mode.as_deref().unwrap_or("nature"))
                    .map_err(|e| format!("op[{step_idx}] cite_sync_preview: {e}"))?;
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] cite_sync_preview: {e}"))?;
                let rep = apply_cite_sync_preview_with_opts(&mut pkg, mode, with_bib)
                    .map_err(|e| format!("op[{step_idx}] cite_sync_preview: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "cite_sync_preview ({} updated)",
                    rep.fields_updated
                ));
            }
            BatchOp::FormatPageBreak { after } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] format_page_break: {e}"))?;
                apply_format_page_break(&mut pkg, &after)
                    .map_err(|e| format!("op[{step_idx}] format_page_break: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!("format_page_break after '{after}'"));
            }
            BatchOp::FormatLandscape { range } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] format_landscape: {e}"))?;
                let (s, e) = apply_format_landscape(&mut pkg, &range)
                    .map_err(|err| format!("op[{step_idx}] format_landscape: {err}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!("format_landscape p{s}..p{e}"));
            }
            BatchOp::FormatPageNum {
                section,
                format,
                restart,
                title_pg,
            } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] format_page_num: {e}"))?;
                apply_format_page_num(&mut pkg, section, format.as_deref(), restart, title_pg)
                    .map_err(|e| format!("op[{step_idx}] format_page_num: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!("format_page_num s{section}"));
            }
            BatchOp::FormatStyleSet {
                style_id,
                range,
                font,
                east_asia,
                size,
                bold,
                italic,
                color,
                align,
            } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] format_style_set: {e}"))?;
                let rep = apply_format_style_set(
                    &mut pkg,
                    &style_id,
                    range.as_deref(),
                    font.as_deref(),
                    east_asia.as_deref(),
                    size.as_deref(),
                    bold,
                    italic,
                    color.as_deref(),
                    align.as_deref(),
                )
                .map_err(|e| format!("op[{step_idx}] format_style_set: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "format_style_set '{}' ({} paras)",
                    rep.resolved_style_id, rep.paragraphs_updated
                ));
            }
            BatchOp::FormatClear { range } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] format_clear: {e}"))?;
                let cnt = apply_format_clear(&mut pkg, &range)
                    .map_err(|e| format!("op[{step_idx}] format_clear: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!("format_clear ({cnt} paras)"));
            }
            BatchOp::FormatToc { kind, after, title } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] format_toc: {e}"))?;
                let k = apply_format_toc(&mut pkg, &kind, after.as_deref(), title.as_deref())
                    .map_err(|e| format!("op[{step_idx}] format_toc: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!("format_toc {k:?}"));
            }
            BatchOp::TableMerge {
                table,
                r1,
                c1,
                r2,
                c2,
            } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] table_merge: {e}"))?;
                apply_table_merge(&mut pkg, table, r1, c1, r2, c2)
                    .map_err(|e| format!("op[{step_idx}] table_merge: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!("table_merge t{table} ({r1},{c1})..({r2},{c2})"));
            }
            BatchOp::TableSplit { table, row, col } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] table_split: {e}"))?;
                apply_table_split(&mut pkg, table, row, col)
                    .map_err(|e| format!("op[{step_idx}] table_split: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!("table_split t{table} ({row},{col})"));
            }
            BatchOp::TableWidths {
                table,
                widths,
                percent,
            } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] table_widths: {e}"))?;
                apply_table_widths(&mut pkg, table, &widths, percent)
                    .map_err(|e| format!("op[{step_idx}] table_widths: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!("table_widths t{table} ({} cols)", widths.len()));
            }
            BatchOp::TableProps {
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
            } => {
                let spec = build_table_props_spec(
                    rows,
                    cols,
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
                )
                .map_err(|e| format!("op[{step_idx}] table_props: {e}"))?;
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] table_props: {e}"))?;
                let rep = apply_table_props(&mut pkg, table, &spec)
                    .map_err(|e| format!("op[{step_idx}] table_props: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "table_props t{table} ({} updates)",
                    rep.replacements
                ));
            }
            BatchOp::ListAdd { kind, after, items } => {
                let parsed = crate::doc_cmds::parse_list_items_vec(&items)
                    .map_err(|e| format!("op[{step_idx}] list_add: {e}"))?;
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] list_add: {e}"))?;
                let (rep, _) = apply_list_add(&mut pkg, &kind, after.as_deref(), &parsed)
                    .map_err(|e| format!("op[{step_idx}] list_add: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "list_add numId={} ({} items)",
                    rep.num_id, rep.items_inserted
                ));
            }
            BatchOp::Split {
                out_dir,
                by,
                ranges,
                prefix,
                force,
            } => {
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] split: {e}"))?;
                let prepared = prepare_split(
                    input,
                    &pkg,
                    &out_dir,
                    by.as_deref(),
                    ranges.as_deref(),
                    prefix.as_deref(),
                    force,
                    commit.dry_run,
                    None,
                )
                .map_err(|e| format!("op[{step_idx}] split: {e}"))?;
                if !commit.dry_run && !force {
                    for planned in prepared.planned_paths() {
                        if planned_split_paths.contains(planned) {
                            return Err(format!(
                                "op[{step_idx}] split: destination '{}' already exists (pass --force to overwrite)",
                                planned.display()
                            ));
                        }
                    }
                }
                planned_split_paths.extend(prepared.planned_paths().iter().cloned());
                details.push(format!(
                    "split {} chunks ({}) -> {}",
                    prepared.report.chunks_created,
                    prepared.report.mode,
                    out_dir.display()
                ));
                pending_splits.push((step_idx, prepared));
            }
            BatchOp::AppendMd {
                md,
                md_file,
                after,
                track,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] append_md: {e}"))?;
                let rep = apply_edit_append_md(
                    &mut pkg,
                    md.as_deref(),
                    md_file.as_deref(),
                    after.as_deref(),
                    use_track,
                    &author,
                )
                .map_err(|e| format!("op[{step_idx}] append_md: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "append_md ({} paras, {} tables)",
                    rep.paragraphs_inserted, rep.tables_inserted
                ));
            }
            BatchOp::MetaSet {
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
            } => {
                let custom_pairs = match custom.as_ref() {
                    Some(cval) => parse_custom_json_value(cval)
                        .map_err(|e| format!("op[{step_idx}] meta_set: {e}"))?,
                    None => Vec::new(),
                };
                let spec = MetaSetSpec {
                    title,
                    creator,
                    subject,
                    description,
                    keywords,
                    category,
                    last_modified_by,
                    company,
                    manager,
                    custom: custom_pairs,
                };
                let rep = apply_meta_set_pkg(&mut pkg, &spec)
                    .map_err(|e| format!("op[{step_idx}] meta_set: {e}"))?;
                details.push(format!(
                    "meta_set (core={}, app={}, custom={})",
                    rep.core_fields_set.len(),
                    rep.app_fields_set.len(),
                    rep.custom_fields_set.len()
                ));
            }
            BatchOp::HeaderFooterSet {
                section,
                slot,
                kind,
                text,
                align,
                page_num,
                num_pages,
                style_ref,
                title_pg,
            } => {
                let parsed_slot = HeaderFooterSlot::parse(&slot)
                    .map_err(|e| format!("op[{step_idx}] header_footer_set: {e}"))?;
                session
                    .sync_to_package(&mut pkg)
                    .map_err(|e| format!("op[{step_idx}] header_footer_set: {e}"))?;
                let rep = apply_header_footer_set(
                    &mut pkg,
                    section,
                    parsed_slot,
                    &kind,
                    text.as_deref(),
                    align.as_deref(),
                    page_num,
                    num_pages,
                    style_ref.as_deref(),
                    title_pg,
                )
                .map_err(|e| format!("op[{step_idx}] header_footer_set: {e}"))?;
                session.invalidate_after_pkg_mutation();
                details.push(format!(
                    "header_footer_set s{} {} ({}) -> {}",
                    rep.section_idx, slot, kind, rep.part_path
                ));
            }
        }
    }

    session.sync_to_package(&mut pkg)?;
    let dry_run = commit.dry_run;
    let save_rep = commit_package(&mut pkg, input, dest, track_used, commit)?;
    for (step_idx, prepared) in pending_splits {
        prepared
            .write()
            .map_err(|e| format!("op[{step_idx}] split: {e}"))?;
    }
    let hashes = crate::output::WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    Ok((
        BatchSummary {
            ops_executed: details.len(),
            track_changes_enabled: track_used,
            dry_run,
            destination: save_rep
                .as_ref()
                .map(|r| r.destination.display().to_string()),
            raw_copied_entries: save_rep.as_ref().map(|r| r.raw_copied_entries),
            rewritten_entries: save_rep.as_ref().map(|r| r.rewritten_entries),
            sha256_before: hashes.sha256_before,
            sha256_after: hashes.sha256_after,
            details,
            warnings,
        },
        session.stats,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_script_cache_invalidates_across_body_and_header_edits() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_batch_cache");
        let base = _dir_guard.path();
        let src = base.join("in.docx");
        let out = base.join("out.docx");

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>First old</w:t></w:r></w:p></w:body></w:document>"#,
        );
        pkg.set_part_string(
            "word/header1.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Draft Header</w:t></w:r></w:p></w:hdr>"#,
        );
        pkg.save_atomic(
            &src,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let script: BatchScript = serde_json::from_str(
            r#"{
                "track_changes": false,
                "ops": [
                    {"op": "insert_after", "para": "p0", "text": "Second para"},
                    {"op": "replace_text", "part": "header1.xml", "para": "p0", "old": "Draft", "new": "Final"},
                    {"op": "replace_text", "para": "p1", "old": "Second para", "new": "Second updated"}
                ]
            }"#,
        )
        .unwrap();

        let rep = execute_batch_script(
            &src,
            Some(&out),
            script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert_eq!(rep.ops_executed, 3);

        let pkg = DocxPackage::open(&out).unwrap();
        let doc_idx =
            DocumentIndex::parse(&pkg.read_part_string("word/document.xml").unwrap()).unwrap();
        assert_eq!(doc_idx.paragraphs.len(), 2);
        assert_eq!(doc_idx.paragraphs[1].final_text, "Second updated");
        let hdr_idx =
            DocumentIndex::parse(&pkg.read_part_string("word/header1.xml").unwrap()).unwrap();
        assert_eq!(hdr_idx.paragraphs[0].final_text, "Final Header");
    }

    #[test]
    fn batch_script_decodes_utf8_and_utf16le_bom_from_bytes_and_file() {
        let json_body = r#"{"track_changes":false,"ops":[{"op":"insert_after","para":"p0","text":"Added via BOM"}]}"#;
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(json_body.as_bytes());
        let parsed_u8 = parse_batch_script_bytes(&utf8_bom).unwrap();
        assert_eq!(parsed_u8.ops.len(), 1);

        let mut utf16_le = vec![0xFF, 0xFE];
        for unit in json_body.encode_utf16() {
            utf16_le.extend_from_slice(&unit.to_le_bytes());
        }
        let parsed_le = parse_batch_script_bytes(&utf16_le).unwrap();
        assert_eq!(parsed_le.ops.len(), 1);

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_batch_bom");
        let base = _dir_guard.path();
        let src = base.join("in.docx");
        let out = base.join("out.docx");
        let script_file = base.join("script_utf16le.json");

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>First</w:t></w:r></w:p></w:body></w:document>"#,
        );
        pkg.save_atomic(
            &src,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();
        std::fs::write(&script_file, &utf16_le).unwrap();

        cmd_batch(
            &src,
            Some(&out),
            &script_file,
            None,
            "Tester",
            None,
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let out_pkg = DocxPackage::open(&out).unwrap();
        let doc_idx =
            DocumentIndex::parse(&out_pkg.read_part_string("word/document.xml").unwrap()).unwrap();
        assert_eq!(doc_idx.paragraphs.len(), 2);
        assert_eq!(doc_idx.paragraphs[1].final_text, "Added via BOM");
    }

    #[test]
    fn batch_supports_append_md_meta_set_and_header_footer_set_atomically() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_batch_ops");
        let base = _dir_guard.path();
        let src = base.join("in.docx");
        let out = base.join("out.docx");
        crate::commands::apply_new(&src, "blank", "a4", Some("Init"), Some("Author"), false)
            .unwrap();

        let script: BatchScript = serde_json::from_value(serde_json::json!({
            "track_changes": false,
            "ops": [
                {
                    "op": "append_md",
                    "md": "## Methods\n\nSynthetic paragraph body.",
                    "after": "p0"
                },
                {
                    "op": "meta_set",
                    "title": "Batch Title",
                    "creator": "Batch Author",
                    "custom": { "ManuscriptTag": "Draft1" }
                },
                {
                    "op": "header_footer_set",
                    "section": 0,
                    "slot": "header",
                    "kind": "default",
                    "text": "Running Header",
                    "align": "right"
                },
                {
                    "op": "header_footer_set",
                    "section": 0,
                    "slot": "footer",
                    "kind": "default",
                    "page_num": true,
                    "align": "center"
                }
            ]
        }))
        .unwrap();

        let rep = execute_batch_script(
            &src,
            Some(&out),
            script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert_eq!(rep.ops_executed, 4);

        let val = crate::commands::build_validate_report(&out).unwrap();
        assert!(val.ok, "validation failed: {:?}", val.part_errors);

        let pkg = DocxPackage::open(&out).unwrap();
        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        let idx = DocumentIndex::parse(&doc_xml).unwrap();
        assert!(
            idx.paragraphs
                .iter()
                .any(|p| p.final_text == "Synthetic paragraph body.")
        );

        let meta = crate::doc_cmds::apply_meta_get(&pkg).unwrap();
        assert_eq!(meta.core_app.title.as_deref(), Some("Batch Title"));
        assert_eq!(meta.core_app.creator.as_deref(), Some("Batch Author"));
        assert_eq!(
            meta.custom.get("ManuscriptTag").map(String::as_str),
            Some("Draft1")
        );

        let hf = crate::format_cmds::apply_header_footer_list(&pkg).unwrap();
        assert!(!hf.sections[0].headers.is_empty());
        assert!(!hf.sections[0].footers.is_empty());
    }

    #[test]
    fn batch_supports_table_props_fit_text_clear_char_spacing_and_pt_strings() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_batch_table_spacing");
        let dir = _dir_guard.path();
        let src = dir.join("in.docx");
        let out = dir.join("out.docx");
        crate::commands::apply_new(&src, "blank", "a4", Some("Batch"), Some("Tester"), false)
            .unwrap();
        let mut pkg = DocxPackage::open(&src).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:rPr><w:spacing w:val="20"/><w:w w:val="90"/></w:rPr><w:t>Lead</w:t></w:r></w:p>"#,
                r#"<w:tbl><w:tr><w:tc><w:tcPr><w:tcFitText/></w:tcPr><w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        crate::commands::commit_package(&mut pkg, &src, &src, false, CommitOptions::default())
            .unwrap();

        let script: BatchScript = serde_json::from_value(serde_json::json!({
            "track_changes": false,
            "ops": [
                {
                    "op": "format_text",
                    "para": "p0",
                    "clear_char_spacing": true
                },
                {
                    "op": "format_para",
                    "para": "p0",
                    "space_before": "0pt",
                    "space_after": 6
                },
                {
                    "op": "table_props",
                    "table": 0,
                    "rows": "0-0",
                    "fit_text": false
                }
            ]
        }))
        .unwrap();

        let rep = execute_batch_script(
            &src,
            Some(&out),
            script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert_eq!(rep.ops_executed, 3);

        let pkg_out = DocxPackage::open(&out).unwrap();
        let xml = pkg_out.read_part_string("word/document.xml").unwrap();
        assert!(!xml.contains("<w:spacing w:val="));
        assert!(!xml.contains("<w:w w:val="));
        assert!(!xml.contains("<w:tcFitText/>"));
        assert!(xml.contains(r#"w:before="0""#));
        assert!(xml.contains(r#"w:after="120""#));
    }

    #[test]
    fn batch_mutually_exclusive_indents_and_preserve_heading_props() {
        let _dir_guard =
            crate::config::TempDirGuard::create_unique("wordx_batch_indents_heading_props");
        let dir = _dir_guard.path();
        let src = dir.join("in.docx");
        let out_default = dir.join("out_default.docx");
        let out_preserve = dir.join("out_preserve.docx");
        crate::commands::apply_new(&src, "blank", "a4", Some("Batch"), Some("Tester"), false)
            .unwrap();
        let mut pkg = DocxPackage::open(&src).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:keepNext/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>Section One</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        crate::commands::commit_package(&mut pkg, &src, &src, false, CommitOptions::default())
            .unwrap();

        // format_para rejects mutually exclusive first_line + hanging
        let bad_script: BatchScript = serde_json::from_value(serde_json::json!({
            "ops": [
                {
                    "op": "format_para",
                    "para": "p0",
                    "first_line": "2ch",
                    "hanging": "2ch"
                }
            ]
        }))
        .unwrap();
        let err = execute_batch_script(
            &src,
            Some(&out_default),
            bad_script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap_err();
        assert!(
            err.contains("mutually exclusive"),
            "expected mutually exclusive error, got: {err}"
        );

        // default strips <w:keepNext/> and <w:outlineLvl/>
        let default_script: BatchScript = serde_json::from_value(serde_json::json!({
            "ops": [
                {
                    "op": "insert_after",
                    "para": "p0",
                    "text": "Default Body"
                }
            ]
        }))
        .unwrap();
        execute_batch_script(
            &src,
            Some(&out_default),
            default_script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        let pkg_def = DocxPackage::open(&out_default).unwrap();
        let xml_def = pkg_def.read_part_string("word/document.xml").unwrap();
        let idx_def = DocumentIndex::parse(&xml_def).unwrap();
        let inserted_def_xml = idx_def.paragraphs[1].span.slice(&xml_def);
        assert!(!inserted_def_xml.contains("keepNext"), "{inserted_def_xml}");
        assert!(
            !inserted_def_xml.contains("outlineLvl"),
            "{inserted_def_xml}"
        );

        // preserve_heading_props=true keeps both properties
        let preserve_script: BatchScript = serde_json::from_value(serde_json::json!({
            "ops": [
                {
                    "op": "insert_after",
                    "para": "p0",
                    "text": "Preserved Heading",
                    "preserve_heading_props": true
                }
            ]
        }))
        .unwrap();
        let pre_res = execute_batch_script(
            &src,
            Some(&out_preserve),
            preserve_script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert!(pre_res.sha256_before.is_none());
        assert_eq!(
            pre_res.sha256_after.as_deref(),
            Some(wordx_pkg::sha256_file_hex(&out_preserve).unwrap().as_str())
        );
        let pkg_pre = DocxPackage::open(&out_preserve).unwrap();
        let xml_pre = pkg_pre.read_part_string("word/document.xml").unwrap();
        let idx_pre = DocumentIndex::parse(&xml_pre).unwrap();
        let inserted_pre_xml = idx_pre.paragraphs[1].span.slice(&xml_pre);
        assert!(inserted_pre_xml.contains("keepNext"), "{inserted_pre_xml}");
        assert!(
            inserted_pre_xml.contains("outlineLvl"),
            "{inserted_pre_xml}"
        );
    }

    #[test]
    fn batch_split_rejects_if_match_and_defers_disk_writes_on_later_failure() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_batch_split_atomic");
        let dir = _dir_guard.path();
        let src = dir.join("in.docx");
        crate::commands::apply_new(
            &src,
            "blank",
            "a4",
            Some("SplitBatch"),
            Some("Tester"),
            false,
        )
        .unwrap();
        let mut pkg = DocxPackage::open(&src).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Part One</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Alpha content</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Part Two</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Beta content</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        crate::commands::commit_package(&mut pkg, &src, &src, false, CommitOptions::default())
            .unwrap();

        // 1. Mismatched --if-match must reject before BatchOp::Split writes anything to disk.
        let split_bad_sha_dir = dir.join("split_bad_sha");
        let bad_sha_script: BatchScript = serde_json::from_value(serde_json::json!({
            "ops": [
                {
                    "op": "split",
                    "out_dir": split_bad_sha_dir,
                    "by": "heading1",
                    "prefix": "sec"
                }
            ]
        }))
        .unwrap();
        let err = execute_batch_script(
            &src,
            None,
            bad_sha_script,
            None,
            "Tester",
            None,
            CommitOptions {
                expected_sha256: Some("0".repeat(64)),
                ..CommitOptions::default()
            },
        )
        .unwrap_err();
        assert!(
            err.contains("concurrent modification detected") && err.contains("expected sha256"),
            "unexpected error: {err}"
        );
        assert!(
            !split_bad_sha_dir.exists(),
            "split output directory must not be created on --if-match failure"
        );

        // 2. Later failing batch op must prevent earlier BatchOp::Split from writing partial slices.
        let split_fail_later_dir = dir.join("split_fail_later");
        let fail_later_script: BatchScript = serde_json::from_value(serde_json::json!({
            "ops": [
                {
                    "op": "split",
                    "out_dir": split_fail_later_dir,
                    "by": "heading1",
                    "prefix": "sec"
                },
                {
                    "op": "replace_text",
                    "para": "p999",
                    "old": "Missing",
                    "new": "Never"
                }
            ]
        }))
        .unwrap();
        let err2 = execute_batch_script(
            &src,
            None,
            fail_later_script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap_err();
        assert!(err2.contains("op[1]"), "unexpected error: {err2}");
        assert!(
            !split_fail_later_dir.exists(),
            "split output directory must not be created when a later batch op fails"
        );

        // 3. Matching uppercase --if-match + valid later op writes both mutated main doc and staged split slices.
        let sha = sha256_file_hex(&src).unwrap();
        let split_ok_dir = dir.join("split_ok");
        let ok_script: BatchScript = serde_json::from_value(serde_json::json!({
            "ops": [
                {
                    "op": "replace_text",
                    "para": "p1",
                    "old": "Alpha content",
                    "new": "Updated alpha"
                },
                {
                    "op": "split",
                    "out_dir": split_ok_dir,
                    "by": "heading1",
                    "prefix": "sec"
                }
            ]
        }))
        .unwrap();
        let rep = execute_batch_script(
            &src,
            None,
            ok_script,
            None,
            "Tester",
            None,
            CommitOptions {
                expected_sha256: Some(format!("  {}  ", sha.to_ascii_uppercase())),
                ..CommitOptions::default()
            },
        )
        .unwrap();
        assert_eq!(rep.ops_executed, 2);
        assert!(split_ok_dir.exists());
        let slices: Vec<_> = std::fs::read_dir(&split_ok_dir)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert_eq!(slices.len(), 2);
        let first_slice_pkg = DocxPackage::open(slices[0].path()).unwrap();
        let first_xml = first_slice_pkg
            .read_part_string("word/document.xml")
            .unwrap();
        let second_slice_pkg = DocxPackage::open(slices[1].path()).unwrap();
        let second_xml = second_slice_pkg
            .read_part_string("word/document.xml")
            .unwrap();
        assert!(
            first_xml.contains("Updated alpha") || second_xml.contains("Updated alpha"),
            "split slices must reflect prior in-memory batch mutations"
        );
    }

    #[test]
    fn batch_replace_text_warns_and_preserves_vert_align() {
        let _dir_guard =
            crate::config::TempDirGuard::create_unique("wordx_batch_replace_vert_align");
        let dir = _dir_guard.path();
        let src = dir.join("batch_units.docx");
        let out_warn = dir.join("batch_warn.docx");
        let out_pres = dir.join("batch_pres.docx");

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t xml:space="preserve">Flux reaches 300 W m</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−2</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &src,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        // 1. Plain batch replace_text without preserve_vert_align surfaces warning in summary & JSON.
        let warn_script: BatchScript = serde_json::from_value(serde_json::json!({
            "ops": [
                {
                    "op": "replace_text",
                    "para": "p0",
                    "old": "Flux reaches 300 W m−2",
                    "new": "Flux exceeds 300 W m−2",
                    "plain": true
                }
            ]
        }))
        .unwrap();
        let warn_summary = execute_batch_script(
            &src,
            Some(&out_warn),
            warn_script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert_eq!(warn_summary.warnings.len(), 1);
        assert_eq!(warn_summary.warnings[0].code, "VERT_ALIGN_FLATTENED");
        let warn_json = serde_json::to_value(&warn_summary).unwrap();
        assert_eq!(
            warn_json["warnings"][0]["code"].as_str(),
            Some("VERT_ALIGN_FLATTENED")
        );

        // 2. Plain batch replace_text WITH preserve_vert_align: true preserves superscript and emits no warnings.
        let pres_script: BatchScript = serde_json::from_value(serde_json::json!({
            "track_changes": true,
            "ops": [
                {
                    "op": "replace_text",
                    "para": "p0",
                    "old": "Flux reaches 300 W m−2",
                    "new": "Flux exceeds 300 W m−2",
                    "plain": true,
                    "preserve_vert_align": true
                }
            ]
        }))
        .unwrap();
        let pres_summary = execute_batch_script(
            &src,
            Some(&out_pres),
            pres_script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert!(pres_summary.warnings.is_empty());
        let pres_json = serde_json::to_value(&pres_summary).unwrap();
        assert!(pres_json.get("warnings").is_none());

        let pkg_out = DocxPackage::open(&out_pres).unwrap();
        let xml_out = pkg_out.read_part_string("word/document.xml").unwrap();
        assert!(xml_out.contains(r#"<w:vertAlign w:val="superscript"/>"#));
        assert!(!xml_out.contains("<w:delText>−2</w:delText>"));
    }

    #[test]
    fn batch_session_coalesces_disjoint_edits_into_single_parse_and_flush() {
        let _dir_guard =
            crate::config::TempDirGuard::create_unique("wordx_batch_coalesce_single_flush");
        let dir = _dir_guard.path();
        let src = dir.join("disjoint.docx");
        let out = dir.join("disjoint_out.docx");

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>Alpha old</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Beta old</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Gamma format text</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Delta format para</w:t></w:r></w:p>"#,
                r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell A</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell B</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                r#"</w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &src,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let script: BatchScript = serde_json::from_value(serde_json::json!({
            "track_changes": false,
            "ops": [
                {"op": "replace_text", "para": "p0", "old": "Alpha old", "new": "Alpha new"},
                {"op": "replace_text", "para": "p1", "old": "Beta old", "new": "Beta new"},
                {"op": "format_text", "para": "p2", "bold": true},
                {"op": "format_para", "para": "p3", "align": "center"},
                {"op": "table_set_cell", "table": 0, "row": 0, "col": 0, "text": "Cell A updated"},
                {"op": "table_set_cell", "table": 1, "row": 0, "col": 0, "text": "Cell B updated"}
            ]
        }))
        .unwrap();

        let (summary, stats) = execute_batch_script_with_stats(
            &src,
            Some(&out),
            script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert_eq!(summary.ops_executed, 6);
        assert_eq!(
            stats.parse_count, 1,
            "disjoint batch must parse DocumentIndex exactly once"
        );
        assert_eq!(
            stats.flush_count, 1,
            "disjoint batch must apply PatchSet flush exactly once"
        );
        assert_eq!(
            stats.pkg_write_count, 1,
            "disjoint batch must write word/document.xml to DocxPackage exactly once"
        );

        let out_pkg = DocxPackage::open(&out).unwrap();
        let out_xml = out_pkg.read_part_string("word/document.xml").unwrap();
        let idx = DocumentIndex::parse(&out_xml).unwrap();
        assert_eq!(idx.paragraphs[0].final_text, "Alpha new");
        assert_eq!(idx.paragraphs[1].final_text, "Beta new");
        assert_eq!(idx.paragraphs[4].final_text, "Cell A updated");
        assert_eq!(idx.paragraphs[5].final_text, "Cell B updated");
        assert!(out_xml.contains("<w:b/>"));
        assert!(out_xml.contains(r#"<w:jc w:val="center"/>"#));
    }

    #[test]
    fn batch_session_matches_single_op_flushed_execution_across_edit_mix() {
        let _dir_guard =
            crate::config::TempDirGuard::create_unique("wordx_batch_differential_equiv");
        let dir = _dir_guard.path();
        let src = dir.join("source.docx");
        let out_coalesced = dir.join("coalesced.docx");
        let out_stepwise = dir.join("stepwise.docx");

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>First </w:t></w:r><w:ins w:id="7" w:author="Seed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>seed</w:t></w:r></w:ins></w:p>"#,
                r#"<w:p><w:r><w:t>Second alpha value</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Third formula placeholder</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Fourth tracked phrase</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Fifth tracked phrase</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>□ Ethics approved</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Seventh formatting target</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Eighth delete me</w:t></w:r></w:p>"#,
                r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>T0C0</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>T0C1</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>T1C0</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                r#"</w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &src,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let ops_json = serde_json::json!([
            {"op": "replace_text", "para": "p1", "old": "alpha", "new": "beta"},
            {"op": "replace_text", "para": "p2", "old": "placeholder", "new": "$x^2$"},
            {"op": "replace_text", "para": "p3", "old": "tracked phrase", "new": "revised phrase", "track": true},
            {"op": "replace_text", "para": "p4", "old": "tracked phrase", "new": "updated phrase", "track": true},
            {"op": "table_set_cell", "table": 0, "row": 0, "col": 0, "text": "T0C0-v1", "track": true},
            {"op": "table_set_cell", "table": 1, "row": 0, "col": 0, "text": "T1C0-v1", "track": true},
            {"op": "table_set_cell", "table": 0, "row": 0, "col": 1, "text": "T0C1-v1"},
            {"op": "checkbox", "label": "Ethics approved", "checked": true},
            {"op": "format_text", "para": "p6", "bold": true},
            {"op": "format_para", "para": "p6", "align": "right"},
            {"op": "replace_text", "anchor": "Second beta value", "old": "beta", "new": "gamma"},
            {"op": "insert_after", "para": "p1", "text": "Inserted after p1"},
            {"op": "delete_para", "anchor": "Eighth delete me"},
            {"op": "replace_text", "para": "p2", "old": "Inserted after p1", "new": "Inserted and edited"}
        ]);
        let ops_arr = ops_json.as_array().unwrap();

        // Coalesced execution in a single BatchDocSession.
        let coalesced_script: BatchScript = serde_json::from_value(serde_json::json!({
            "track_changes": false,
            "ops": ops_json
        }))
        .unwrap();
        let (coalesced_summary, _stats) = execute_batch_script_with_stats(
            &src,
            Some(&out_coalesced),
            coalesced_script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert_eq!(coalesced_summary.ops_executed, ops_arr.len());

        // Single-op flushed execution (each op runs in its own 1-op batch).
        std::fs::copy(&src, &out_stepwise).unwrap();
        for op_val in ops_arr {
            let single_script: BatchScript = serde_json::from_value(serde_json::json!({
                "track_changes": false,
                "ops": [op_val]
            }))
            .unwrap();
            execute_batch_script(
                &out_stepwise,
                None,
                single_script,
                None,
                "Tester",
                None,
                CommitOptions::default(),
            )
            .unwrap();
        }

        let normalize_dates = |xml: &str| -> String {
            let re = regex::Regex::new(r#"w:date="[^"]*""#).unwrap();
            re.replace_all(xml, r#"w:date="NORM""#).into_owned()
        };

        let coalesced_xml = DocxPackage::open(&out_coalesced)
            .unwrap()
            .read_part_string("word/document.xml")
            .unwrap();
        let stepwise_xml = DocxPackage::open(&out_stepwise)
            .unwrap()
            .read_part_string("word/document.xml")
            .unwrap();

        assert_eq!(
            normalize_dates(&coalesced_xml),
            normalize_dates(&stepwise_xml),
            "coalesced BatchDocSession output must be byte-identical to single-op flushed mode"
        );
        assert!(
            coalesced_xml.contains(
                r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math""#
            ),
            "math insertion must add xmlns:m on flush"
        );
        let idx = DocumentIndex::parse(&coalesced_xml).unwrap();
        assert!(
            idx.revision_stats.duplicate_rev_ids.is_empty(),
            "coalesced Track Changes must not produce duplicate w:id values: {:?}",
            idx.revision_stats.duplicate_rev_ids
        );
    }

    #[test]
    fn batch_replace_text_non_document_part_parses_once_and_rejects_bad_ignorable() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_batch_non_doc_part");
        let dir = _dir_guard.path();
        let src_ok = dir.join("hdr_ok.docx");
        let out_ok = dir.join("hdr_ok_out.docx");
        let src_bad = dir.join("hdr_bad.docx");
        let out_bad = dir.join("hdr_bad_out.docx");

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();

        // 1. Valid header1.xml parses once and updates cleanly.
        let mut pkg_ok = DocxPackage::from_bytes(empty_zip.clone()).unwrap();
        pkg_ok.set_part_string(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Body</w:t></w:r></w:p></w:body></w:document>"#,
        );
        pkg_ok.set_part_string(
            "word/header1.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:hdr xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" mc:Ignorable="w14"><w:p><w:r><w:t>Draft Header</w:t></w:r></w:p></w:hdr>"#,
        );
        pkg_ok
            .save_atomic(
                &src_ok,
                wordx_pkg::SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();

        let ok_script: BatchScript = serde_json::from_value(serde_json::json!({
            "ops": [
                {"op": "replace_text", "part": "header1.xml", "para": "p0", "old": "Draft", "new": "Final"}
            ]
        }))
        .unwrap();
        let (summary, stats) = execute_batch_script_with_stats(
            &src_ok,
            Some(&out_ok),
            ok_script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert_eq!(summary.ops_executed, 1);
        assert_eq!(
            stats.non_doc_parse_count, 1,
            "non-document replace_text must call DocumentIndex::parse exactly once"
        );
        assert_eq!(stats.parse_count, 0);
        let hdr_xml = DocxPackage::open(&out_ok)
            .unwrap()
            .read_part_string("word/header1.xml")
            .unwrap();
        let hdr_idx = DocumentIndex::parse(&hdr_xml).unwrap();
        assert_eq!(hdr_idx.paragraphs[0].final_text, "Final Header");

        // 2. Invalid mc:Ignorable on word/header1.xml is rejected by PatchSet::apply.
        let mut pkg_bad = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg_bad.set_part_string(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Body</w:t></w:r></w:p></w:body></w:document>"#,
        );
        pkg_bad.set_part_string(
            "word/header1.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:hdr xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" mc:Ignorable="w15"><w:p><w:r><w:t>Draft Header</w:t></w:r></w:p></w:hdr>"#,
        );
        pkg_bad
            .save_atomic(
                &src_bad,
                wordx_pkg::SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();

        let bad_script: BatchScript = serde_json::from_value(serde_json::json!({
            "ops": [
                {"op": "replace_text", "part": "header1.xml", "para": "p0", "old": "Draft", "new": "Final"}
            ]
        }))
        .unwrap();
        let err = execute_batch_script(
            &src_bad,
            Some(&out_bad),
            bad_script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap_err();
        assert!(
            err.contains("mc:Ignorable") && err.contains("w15"),
            "expected mc:Ignorable rejection for undeclared prefix, got: {err}"
        );
    }

    #[test]
    fn batch_multiline_table_set_cell_flushes_before_subsequent_para_selectors() {
        let _dir_guard = crate::config::TempDirGuard::create_unique(
            "wordx_batch_multiline_table_cell_para_shift",
        );
        let dir = _dir_guard.path();
        let src = dir.join("source.docx");
        let out_coalesced = dir.join("coalesced.docx");
        let out_stepwise = dir.join("stepwise.docx");

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell initial</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
                r#"<w:p><w:r><w:t>After table one</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>After table two</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>After table three</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
        );
        pkg.save_atomic(
            &src,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        // Multi-line table_set_cell adds/removes paragraphs inside the cell and shifts
        // subsequent para_idx values; verify replace_text (Index), format_text (Range),
        // and format_para (List & All) all resolve against refreshed indices.
        let ops_json = serde_json::json!([
            {"op": "table_set_cell", "table": 0, "row": 0, "col": 0, "text": "L1\nL2"},
            {"op": "replace_text", "para": "p2", "old": "After table one", "new": "After table one updated"},
            {"op": "table_set_cell", "table": 0, "row": 0, "col": 0, "text": "A1\nA2\nA3"},
            {"op": "format_text", "range": "p4-p5", "bold": true},
            {"op": "table_set_cell", "table": 0, "row": 0, "col": 0, "text": "B1\nB2"},
            {"op": "format_para", "para": "p3,p4", "align": "center"},
            {"op": "table_set_cell", "table": 0, "row": 0, "col": 0, "text": "C1\nC2\nC3"},
            {"op": "format_para", "all": true, "space_after": "6pt"}
        ]);
        let ops_arr = ops_json.as_array().unwrap();

        let coalesced_script: BatchScript = serde_json::from_value(serde_json::json!({
            "track_changes": false,
            "ops": ops_json
        }))
        .unwrap();
        let coalesced_summary = execute_batch_script(
            &src,
            Some(&out_coalesced),
            coalesced_script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert_eq!(coalesced_summary.ops_executed, ops_arr.len());

        std::fs::copy(&src, &out_stepwise).unwrap();
        for op_val in ops_arr {
            let single_script: BatchScript = serde_json::from_value(serde_json::json!({
                "track_changes": false,
                "ops": [op_val]
            }))
            .unwrap();
            execute_batch_script(
                &out_stepwise,
                None,
                single_script,
                None,
                "Tester",
                None,
                CommitOptions::default(),
            )
            .unwrap();
        }

        let coalesced_xml = DocxPackage::open(&out_coalesced)
            .unwrap()
            .read_part_string("word/document.xml")
            .unwrap();
        let stepwise_xml = DocxPackage::open(&out_stepwise)
            .unwrap()
            .read_part_string("word/document.xml")
            .unwrap();
        assert_eq!(
            coalesced_xml, stepwise_xml,
            "multi-line table_set_cell followed by para_idx/range/list/all ops must match stepwise execution"
        );

        let idx = DocumentIndex::parse(&coalesced_xml).unwrap();
        assert_eq!(idx.paragraphs.len(), 6);
        assert_eq!(idx.paragraphs[0].final_text, "C1");
        assert_eq!(idx.paragraphs[1].final_text, "C2");
        assert_eq!(idx.paragraphs[2].final_text, "C3");
        assert_eq!(idx.paragraphs[3].final_text, "After table one updated");
        assert_eq!(idx.paragraphs[4].final_text, "After table two");
        assert_eq!(idx.paragraphs[5].final_text, "After table three");
    }
}
