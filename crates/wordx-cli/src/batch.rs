use std::collections::{BTreeSet, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wordx_pkg::{DocxPackage, sha256_file_hex};
use wordx_review::edit::{
    ReplaceTextOptions, ReplaceTextReport, VertAlignWarning, edit_replace_text_detailed,
    edit_replace_text_into_patches,
};
use wordx_review::{
    AddCommentPatchResult, AddHyperlinkPatchResult, AddNotePatchResult, AlignKind,
    CommentAllocState, EditOptions, EditReport, FormatPreset, FormatReport, FormatTrackOptions,
    HeaderFooterSlot, IndentSpec, LineNumberMode, LineSpacingSpec, MetaSetSpec, NoteKind,
    OrientationKind, PageLayoutSpec, PaperKind, ParaFormatSpec, ParaScope, ParaSelector, RichMode,
    TablePreset, TablePropsSpec, TextFormatSpec, add_comment_into_patches,
    add_hyperlink_into_patches, add_note_into_patches, clear_direct_formatting_paras_into_patches,
    edit_delete_paragraph_into_patches, edit_insert_paragraph_into_patches,
    ensure_comments_in_content_types, ensure_comments_in_rels, ensure_notes_in_content_types,
    ensure_notes_in_rels, format_page_with_track,
    format_para_with_clear_tabs_into_patches_with_track, format_preset_with_track,
    format_text_into_patches_with_track, max_note_id, max_rel_id_in_rels, normalize_color,
    parse_font_size_pt, parse_length_twips, parse_pt_value, resolve_paragraph, resolve_scope,
    table_append_row_into_patches, table_set_cell_into_patches,
    table_set_col_widths_in_section_into_patches, table_set_props_into_patches_with_track,
    table_style_preset_into_patches_with_track, toggle_checkbox_into_patches,
};
use wordx_span::{DocumentIndex, OMML_NS_URI, PatchSet, ensure_part_xmlns};

use crate::cite_cmds::{
    apply_cite_bib_init, apply_cite_edit_with_specs, apply_cite_inject_with_specs,
    apply_cite_sync_preview_with_opts, build_inject_item_specs, parse_citation_mode,
    parse_preview_cite_style, resolve_inject_display_and_locator_label,
};
use crate::commands::{
    CommitOptions, apply_cite_unlink, commit_package, parse_range, parse_unlink_scope,
    resolve_part_path, strip_comments_from_package,
};
use crate::doc_cmds::{
    PreparedSplit, apply_footnote_delete_with_opts, apply_list_add, apply_meta_set_pkg,
    apply_sanitize, expand_self_closing_root_tag, parse_custom_json_value, prepare_split,
};
use crate::edit_cmds::apply_edit_append_md_ext_with_opts;
use crate::figure_cmds::{
    XrefReorderOptions, apply_figure_insert, apply_figure_renumber, apply_figure_reorder,
    apply_figure_replace, apply_figure_sync, parse_renumber_rule,
};
use crate::format_cmds::{
    apply_format_landscape, apply_format_page_break, apply_format_page_num, apply_format_style_set,
    apply_format_toc, apply_header_footer_set, build_para_scope,
};
use crate::review_cmds::{apply_comments_resolve, apply_review_accept, apply_review_reject};
use crate::table_cmds::{
    apply_eq_link, apply_eq_sync, apply_table_insert_row, apply_table_link, apply_table_merge,
    apply_table_reorder, apply_table_split, apply_table_sync, build_table_props_spec,
    parse_usize_list,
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

/// Top-level batch transaction script containing global defaults and an ordered list of operations.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct BatchScript {
    /// Default Track Changes setting for operations that support tracked edits (can be overridden per op).
    #[serde(default, alias = "track")]
    pub track_changes: Option<bool>,
    /// Author name recorded on Track Changes revisions and comments.
    #[serde(default)]
    pub author: Option<String>,
    /// Ordered sequence of surgical document operations executed atomically.
    pub ops: Vec<BatchOp>,
}

/// Discriminated union of all 54 atomic operations supported by `wordx_batch`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BatchOp {
    /// Surgically replace text inside a target paragraph while preserving protected math and citation barriers.
    ReplaceText {
        /// Optional OOXML part selector (`body`, `header1`, `footer1`, `footnotes`, `endnotes`, or `word/...`).
        #[serde(default)]
        part: Option<String>,
        /// Target paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`).
        #[serde(default)]
        para: Option<String>,
        /// Unique visible-text anchor substring used to locate the target paragraph when `para` is omitted.
        #[serde(default)]
        anchor: Option<String>,
        /// Substring to replace within the resolved paragraph.
        old: String,
        /// Replacement text (supports WordX rich inline markup unless `plain` is true).
        new: String,
        /// Replace all occurrences in the paragraph instead of requiring a single match.
        #[serde(default)]
        all: bool,
        /// Treat `new` as literal plain text rather than parsing inline markup.
        #[serde(default)]
        plain: bool,
        /// Enable or disable Track Changes for this operation (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
        /// Emit word-level Track Changes diffs instead of full-span replacement when tracking (default true).
        #[serde(default = "default_true")]
        word_diff: bool,
        /// Preserve matching inline `<w:vertAlign>` superscript/subscript spans during replacement.
        #[serde(default)]
        preserve_vert_align: bool,
    },
    /// Insert a new style-matched paragraph immediately after a target paragraph.
    InsertAfter {
        /// Target anchor paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`).
        #[serde(default)]
        para: Option<String>,
        /// Unique visible-text anchor substring identifying the reference paragraph.
        #[serde(default)]
        anchor: Option<String>,
        /// Paragraph text to insert (supports inline markup unless `plain` is true).
        text: String,
        /// Treat `text` as literal plain text without inline markup parsing.
        #[serde(default)]
        plain: bool,
        /// Enable or disable Track Changes for this insertion (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
        /// Preserve cloned `<w:keepNext/>` and `<w:outlineLvl>` properties when inserting after a heading (default false).
        #[serde(default)]
        preserve_heading_props: bool,
    },
    /// Insert a new style-matched paragraph immediately before a target paragraph.
    InsertBefore {
        /// Target anchor paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`).
        #[serde(default)]
        para: Option<String>,
        /// Unique visible-text anchor substring identifying the reference paragraph.
        #[serde(default)]
        anchor: Option<String>,
        /// Paragraph text to insert (supports inline markup unless `plain` is true).
        text: String,
        /// Treat `text` as literal plain text without inline markup parsing.
        #[serde(default)]
        plain: bool,
        /// Enable or disable Track Changes for this insertion (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
        /// Preserve cloned `<w:keepNext/>` and `<w:outlineLvl>` properties when inserting before a heading (default false).
        #[serde(default)]
        preserve_heading_props: bool,
    },
    /// Delete a target paragraph with optional Track Changes and citation protection guard.
    DeletePara {
        /// Target paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`).
        #[serde(default)]
        para: Option<String>,
        /// Unique visible-text anchor substring identifying the paragraph to delete.
        #[serde(default)]
        anchor: Option<String>,
        /// Allow deleting a paragraph that contains live Zotero/EndNote citation fields.
        #[serde(default)]
        allow_citation_delete: bool,
        /// Record deletion as Track Changes instead of removing XML directly (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
    },
    /// Replace text inside a specific table cell identified by 0-based table, row, and column indices.
    TableSetCell {
        /// 0-based table index in document order.
        table: usize,
        /// 0-based row index within the table.
        row: usize,
        /// 0-based column index within the row.
        col: usize,
        /// New cell text content.
        text: String,
        /// Parse WordX inline markup (`**bold**`, `*italic*`, `$math$`, etc.) in `text`.
        #[serde(default)]
        markup: bool,
        /// Record cell edit as Track Changes (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
    },
    /// Append a new row to the end of a table, cloning formatting from the previous row.
    TableAppendRow {
        /// 0-based table index in document order.
        table: usize,
        /// Cell text values for each column in the appended row.
        cells: Vec<String>,
        /// Parse WordX inline markup in each cell string.
        #[serde(default)]
        markup: bool,
        /// Record row insertion as Track Changes (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
    },
    /// Toggle a checkbox matching a label string to checked or unchecked state.
    Checkbox {
        /// Label text identifying the target checkbox.
        label: String,
        /// Desired checked state (`true` for checked, `false` for unchecked).
        checked: bool,
        /// Record checkbox change as Track Changes (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
    },
    /// Accept all Track Changes revisions across reviewable parts or a single specified part.
    AcceptAll {
        /// Also strip all reviewer comments when accepting revisions.
        #[serde(default)]
        strip_comments: bool,
        /// Optional OOXML part to scope acceptance (`body`, `header1`, `footnotes`, etc.).
        #[serde(default)]
        part: Option<String>,
    },
    /// Remove all reviewer comments and comment range markers from the package.
    StripComments,
    /// Unlink dynamic citation fields into static plain text.
    UnlinkCitations {
        /// Citation system scope to unlink (`all`, `zotero`, `endnote`, `mendeley`, `noteexpress`; default `all`).
        #[serde(default = "default_all_kinds")]
        kinds: String,
    },
    /// Apply run-level typography formatting (font, size, color, bold, italic) to scoped paragraphs.
    FormatText {
        /// Apply formatting to all body paragraphs.
        #[serde(default)]
        all: bool,
        /// Include table paragraphs when `all` is true.
        #[serde(default)]
        include_tables: bool,
        /// Paragraph index range (e.g. `p0..p10` or `p0-p10`).
        #[serde(default)]
        range: Option<String>,
        /// Single paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`).
        #[serde(default)]
        para: Option<String>,
        /// Unique visible-text anchor substring for selecting a paragraph.
        #[serde(default)]
        anchor: Option<String>,
        /// Filter target paragraphs by style name.
        #[serde(default)]
        style: Option<String>,
        /// Latin font family name (e.g. `Times New Roman`).
        #[serde(default)]
        font: Option<String>,
        /// East Asian font family name (e.g. `SimSun`).
        #[serde(default)]
        east_asia: Option<String>,
        /// Font size in points or Chinese size keyword (e.g. `12pt`, `10.5`, `12`).
        #[serde(default)]
        size: Option<String>,
        /// Hex RGB text color (e.g. `000000` or `#1F4E79`).
        #[serde(default)]
        color: Option<String>,
        /// Set or clear bold run formatting.
        #[serde(default)]
        bold: Option<bool>,
        /// Set or clear italic run formatting.
        #[serde(default)]
        italic: Option<bool>,
        /// Strip explicit character spacing (`<w:spacing>`) and horizontal scale (`<w:w>`) overrides.
        #[serde(default)]
        clear_char_spacing: bool,
        /// Emit OOXML `<w:rPrChange>` property Track Changes for this run-formatting op (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
        /// Optional Track Changes author override for this op when `track=true`.
        #[serde(default)]
        author: Option<String>,
    },
    /// Apply paragraph-level formatting (alignment, spacing, indentation, style, line-number suppression).
    FormatPara {
        /// Apply formatting to all body paragraphs.
        #[serde(default)]
        all: bool,
        /// Include table paragraphs when `all` is true.
        #[serde(default)]
        include_tables: bool,
        /// Paragraph index range (e.g. `p0..p10`).
        #[serde(default)]
        range: Option<String>,
        /// Single paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`).
        #[serde(default)]
        para: Option<String>,
        /// Unique visible-text anchor substring for selecting a paragraph.
        #[serde(default)]
        anchor: Option<String>,
        /// Filter target paragraphs by existing style name.
        #[serde(default)]
        style: Option<String>,
        /// Paragraph alignment (`left`, `center`, `right`, `both`, `justify`).
        #[serde(default)]
        align: Option<String>,
        /// Line spacing specification (e.g. `1.5`, `2.0`, `1.15`, `20pt`, `exact:22pt`, `atleast:18pt`).
        #[serde(default)]
        line_spacing: Option<String>,
        /// Space before paragraph in points as a number or pt string (e.g. `0`, `6pt`).
        #[serde(default, deserialize_with = "deserialize_opt_pt_value")]
        #[schemars(with = "Option<crate::mcp_schema::NumberOrString>")]
        space_before: Option<f32>,
        /// Space after paragraph in points as a number or pt string (e.g. `6`, `6pt`).
        #[serde(default, deserialize_with = "deserialize_opt_pt_value")]
        #[schemars(with = "Option<crate::mcp_schema::NumberOrString>")]
        space_after: Option<f32>,
        /// First-line indent length (e.g. `2ch`, `0.5in`, `21pt`, `0`).
        #[serde(default)]
        first_line: Option<String>,
        /// Hanging indent length (e.g. `0.5in`, `2ch`, `21pt`).
        #[serde(default)]
        hanging: Option<String>,
        /// Assign a new paragraph style ID (e.g. `Heading1`, `Normal`).
        #[serde(default)]
        set_style: Option<String>,
        /// Enable or disable `<w:suppressLineNumbers/>` on targeted paragraphs.
        #[serde(default)]
        suppress_line_numbers: Option<bool>,
        /// Emit OOXML `<w:pPrChange>` property Track Changes for this paragraph-formatting op (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
        /// Optional Track Changes author override for this op when `track=true`.
        #[serde(default)]
        author: Option<String>,
    },
    /// Configure page paper size, orientation, margins, and line numbering.
    FormatPage {
        /// Paper size preset (`a4`, `letter`).
        #[serde(default)]
        paper: Option<String>,
        /// Page orientation (`portrait`, `landscape`).
        #[serde(default)]
        orientation: Option<String>,
        /// Uniform page margin length string (e.g. `1in`, `2.54cm`, `72pt`).
        #[serde(default)]
        margin: Option<String>,
        /// Line numbering mode (`continuous`, `page`, `section`, `off`).
        #[serde(default)]
        line_numbers: Option<String>,
        /// Emit OOXML `<w:sectPrChange>` property Track Changes for this page-layout op (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
        /// Optional Track Changes author override for this op when `track=true`.
        #[serde(default)]
        author: Option<String>,
    },
    /// Apply a built-in typography and page-layout preset (e.g. `nature`, `academic-en`, `academic-zh`).
    FormatPreset {
        /// Preset name to apply.
        preset: String,
        /// Emit OOXML property Track Changes for preset formatting changes (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
        /// Optional Track Changes author override for this op when `track=true`.
        #[serde(default)]
        author: Option<String>,
    },
    /// Inject a live Zotero CSL citation field, yellow placeholder, or EndNote temporary marker.
    CiteInject {
        /// Target paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`).
        #[serde(default)]
        para: Option<String>,
        /// Unique visible-text anchor substring identifying the target paragraph.
        #[serde(default)]
        anchor: Option<String>,
        /// Substring within the paragraph immediately after which to insert the citation.
        #[serde(default)]
        after: Option<String>,
        /// Zotero item keys, DOIs, or BibTeX citation keys to include in the citation cluster.
        #[serde(default)]
        keys: Vec<String>,
        /// Display label text for placeholder or explicit citation rendering.
        #[serde(default)]
        label: Option<String>,
        /// Override visible citation display text (e.g. `[1]`).
        #[serde(default)]
        display: Option<String>,
        /// Page/section/figure locator value for single-item citations (e.g. `42-45`).
        #[serde(default)]
        locator: Option<String>,
        /// CSL locator label type (e.g. `page`, `chapter`, `figure`, `section`).
        #[serde(default)]
        locator_label: Option<String>,
        /// Text prefix placed before the citation item (e.g. `see `).
        #[serde(default)]
        prefix: Option<String>,
        /// Text suffix placed after the citation item.
        #[serde(default)]
        suffix: Option<String>,
        /// Suppress the author name in author-year citations.
        #[serde(default, alias = "suppress-author")]
        suppress_author: bool,
        /// Per-item CSL specification objects (`key`, `locator`, `label`, `prefix`, `suffix`, `suppress_author`).
        #[serde(default)]
        #[schemars(with = "Option<Vec<crate::mcp_schema::JsonObject>>")]
        item_specs: Option<serde_json::Value>,
        /// Citation injection mode (`live`, `placeholder`, `endnote`).
        #[serde(default)]
        mode: Option<String>,
        /// Path to local Zotero SQLite database (`zotero.sqlite`).
        #[serde(default)]
        db: Option<PathBuf>,
        /// Path to external `.bib`, `.ris`, or CSL-JSON bibliography file.
        #[serde(default)]
        bib: Option<PathBuf>,
        /// Citation style identifier or slug (e.g. `nature`, `apa`).
        #[serde(default)]
        style: Option<String>,
        /// Format numeric citation display text as superscript (default true).
        #[serde(default = "default_true")]
        superscript: bool,
        /// Record citation injection as Track Changes (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
    },
    /// Replace an existing DrawingML figure's embedded image media and optional dimensions.
    FigureReplace {
        /// 0-based figure index in document order.
        figure: usize,
        /// Path to the replacement image file (PNG, JPEG, TIFF, etc.).
        image: PathBuf,
        /// Optional target display width in centimeters.
        #[serde(default)]
        width_cm: Option<f64>,
        /// Optional target display height in centimeters.
        #[serde(default)]
        height_cm: Option<f64>,
    },
    /// Insert a new DrawingML figure paragraph after an anchor with optional caption and alt text.
    FigureInsert {
        /// Path to the image file to embed.
        image: PathBuf,
        /// Target anchor paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`).
        #[serde(default)]
        para: Option<String>,
        /// Unique visible-text anchor substring identifying the reference paragraph.
        #[serde(default)]
        anchor: Option<String>,
        /// Optional display width in centimeters.
        #[serde(default)]
        width_cm: Option<f64>,
        /// Optional display height in centimeters.
        #[serde(default)]
        height_cm: Option<f64>,
        /// Optional caption paragraph text inserted with the figure.
        #[serde(default)]
        caption: Option<String>,
        /// Optional DrawingML alt-text description (`wp:docPr/@descr`).
        #[serde(default)]
        descr: Option<String>,
    },
    /// Renumber figure captions and prose cross-references by offset or explicit mapping.
    FigureRenumber {
        /// Starting figure number affected by `delta`.
        #[serde(default)]
        from: Option<usize>,
        /// Signed integer offset added to figure numbers `>= from`.
        #[serde(default)]
        delta: Option<isize>,
        /// Explicit old-to-new renumbering map string (e.g. `3->2,4->3`).
        #[serde(default)]
        map: Option<String>,
        /// Record renumbering edits as Track Changes (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
    },
    /// Auto-synchronize sequential figure numbers across captions and in-text references.
    FigureSync {
        /// Figure numbering scope (`main`, `extended_data`, `supplementary`).
        #[serde(default)]
        scope: Option<String>,
        /// Numbering style (`auto`, `flat`, `chapter`).
        #[serde(default)]
        numbering: Option<String>,
        /// Optional chapter prefix override for chapter-based numbering.
        #[serde(default)]
        chapter: Option<String>,
        /// Optional custom figure label prefix (e.g. `Extended Data Fig.`).
        #[serde(default)]
        label: Option<String>,
        /// Record sync edits as Track Changes (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
    },
    /// Physically reorder or delete figure blocks and update all cross-references.
    FigureReorder {
        /// Figure numbering scope (`main`, `extended_data`, `supplementary`).
        #[serde(default)]
        scope: Option<String>,
        /// New 1-based figure order specification (e.g. `2,1,3`).
        #[serde(default)]
        order: Option<String>,
        /// Comma-separated 1-based figure numbers to delete.
        #[serde(default)]
        delete: Option<String>,
        /// Numbering style (`auto`, `flat`, `chapter`).
        #[serde(default)]
        numbering: Option<String>,
        /// Optional chapter prefix override for chapter-based numbering.
        #[serde(default)]
        chapter: Option<String>,
        /// Optional custom figure label prefix.
        #[serde(default)]
        label: Option<String>,
        /// Record reorder edits as Track Changes (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
    },
    /// Add a reviewer comment or threaded reply anchored to a paragraph or substring.
    CommentsAdd {
        /// Target paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`).
        #[serde(default)]
        para: Option<String>,
        /// Unique visible-text anchor substring identifying the target paragraph.
        #[serde(default)]
        anchor: Option<String>,
        /// Optional substring within the paragraph to highlight as the comment anchor range.
        #[serde(default)]
        target_text: Option<String>,
        /// Body text of the reviewer comment.
        text: String,
        /// Optional author initials shown on the comment.
        #[serde(default)]
        initials: Option<String>,
        /// Optional parent comment ID to create a threaded reply.
        #[serde(default)]
        reply_to: Option<String>,
    },
    /// Mark an existing reviewer comment as resolved or reopen it.
    CommentsResolve {
        /// Comment ID to resolve or reopen.
        id: String,
        /// Reopen a previously resolved comment when true.
        #[serde(default)]
        reopen: bool,
    },
    /// Auto-synchronize sequential table numbers across captions and prose cross-references.
    TableSync {
        /// Table numbering scope (`main`, `extended_data`, `supplementary`).
        #[serde(default)]
        scope: Option<String>,
        /// Numbering style (`auto`, `flat`, `chapter`).
        #[serde(default)]
        numbering: Option<String>,
        /// Optional chapter prefix override for chapter-based numbering.
        #[serde(default)]
        chapter: Option<String>,
        /// Optional custom table label prefix.
        #[serde(default)]
        label: Option<String>,
        /// Record sync edits as Track Changes (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
    },
    /// Physically reorder or delete tables and update all table cross-references.
    TableReorder {
        /// Table numbering scope (`main`, `extended_data`, `supplementary`).
        #[serde(default)]
        scope: Option<String>,
        /// New 1-based table order specification (e.g. `2,1,3`).
        #[serde(default)]
        order: Option<String>,
        /// Comma-separated 1-based table numbers to delete.
        #[serde(default)]
        delete: Option<String>,
        /// Numbering style (`auto`, `flat`, `chapter`).
        #[serde(default)]
        numbering: Option<String>,
        /// Optional chapter prefix override for chapter-based numbering.
        #[serde(default)]
        chapter: Option<String>,
        /// Optional custom table label prefix.
        #[serde(default)]
        label: Option<String>,
        /// Record reorder edits as Track Changes (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
    },
    /// Convert plain table captions and mentions into native Word SEQ/REF cross-reference fields.
    TableLink {
        /// Table numbering scope (`main`, `extended_data`, `supplementary`).
        #[serde(default)]
        scope: Option<String>,
        /// Numbering style (`auto`, `flat`, `chapter`).
        #[serde(default)]
        numbering: Option<String>,
        /// Optional custom table label prefix.
        #[serde(default)]
        label: Option<String>,
    },
    /// Apply a table border/typography style preset (e.g. `three-line`, `apa`, `ieee`, `grid`).
    TableStyle {
        /// 0-based table index (default 0).
        #[serde(default)]
        table: usize,
        /// Table style preset name (default `three-line`).
        #[serde(default = "default_three_line")]
        preset: String,
        /// Emit OOXML `<w:tblPrChange>`/`<w:tcPrChange>`/`<w:trPrChange>` property Track Changes (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
        /// Optional Track Changes author override for this op when `track=true`.
        #[serde(default)]
        author: Option<String>,
    },
    /// Insert a new row before a specified 0-based row index in a table.
    TableInsertRow {
        /// 0-based table index (default 0).
        #[serde(default)]
        table: usize,
        /// 0-based row index before which the new row is inserted.
        before_row: usize,
        /// Cell text values for each column in the inserted row.
        cells: Vec<String>,
        /// Parse WordX inline markup in cell text values.
        #[serde(default)]
        markup: bool,
        /// Record row insertion as Track Changes (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
    },
    /// Delete a specific 0-based row from a table with optional citation guard.
    TableDeleteRow {
        /// 0-based table index (default 0).
        #[serde(default)]
        table: usize,
        /// 0-based row index to delete.
        row: usize,
        /// Allow deleting a row containing live citation fields.
        #[serde(default)]
        allow_citation_delete: bool,
        /// Record row deletion as Track Changes (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
    },
    /// Auto-synchronize sequential equation numbers across display equations and prose mentions.
    EqSync {
        /// Numbering style (`auto`, `flat`, `chapter`).
        #[serde(default)]
        numbering: Option<String>,
        /// Record sync edits as Track Changes (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
    },
    /// Link display equation numbers and prose mentions into native bookmarks and SEQ/REF fields.
    EqLink {
        /// Numbering style (`auto`, `flat`, `chapter`).
        #[serde(default)]
        numbering: Option<String>,
    },
    /// Selectively accept Track Changes revisions matching revision IDs and/or author.
    ReviewAccept {
        /// Revision `w:id` values to accept.
        #[serde(default)]
        ids: Vec<String>,
        /// Accept only revisions authored by this reviewer name.
        #[serde(default)]
        author: Option<String>,
    },
    /// Selectively reject Track Changes revisions matching revision IDs, author, or all revisions.
    ReviewReject {
        /// Revision `w:id` values to reject.
        #[serde(default)]
        ids: Vec<String>,
        /// Reject only revisions authored by this reviewer name.
        #[serde(default)]
        author: Option<String>,
        /// Reject all Track Changes revisions in the document.
        #[serde(default)]
        all: bool,
    },
    /// Insert a footnote or endnote anchored to a paragraph or substring.
    FootnoteAdd {
        /// Target paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`).
        #[serde(default)]
        para: Option<String>,
        /// Unique visible-text anchor substring identifying the target paragraph.
        #[serde(default)]
        anchor: Option<String>,
        /// Optional substring within the paragraph after which to insert the note reference mark.
        #[serde(default)]
        after: Option<String>,
        /// Body text of the footnote or endnote.
        text: String,
        /// Insert an endnote instead of a footnote when true.
        #[serde(default)]
        endnote: bool,
    },
    /// Delete a footnote or endnote by numeric ID.
    FootnoteDelete {
        /// Numeric footnote/endnote ID to delete.
        id: u64,
        /// Target endnotes (`word/endnotes.xml`) instead of footnotes when true.
        #[serde(default)]
        endnote: bool,
        /// Allow deleting a note that contains live citation fields.
        #[serde(default)]
        allow_citation_delete: bool,
    },
    /// Wrap target text in a paragraph with an external OOXML hyperlink.
    LinkAdd {
        /// Target paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`).
        #[serde(default)]
        para: Option<String>,
        /// Unique visible-text anchor substring identifying the target paragraph.
        #[serde(default)]
        anchor: Option<String>,
        /// Visible substring in the paragraph to turn into a hyperlink.
        target_text: String,
        /// Destination URL (`https://...`, `mailto:...`, etc.).
        url: String,
    },
    /// Strip identifying metadata, optionally anonymize author names, and strip `rsid` attributes.
    Sanitize {
        /// Replacement author name used to anonymize Track Changes and comments.
        #[serde(default)]
        anonymize_authors: Option<String>,
        /// Strip OOXML revision-save ID (`w:rsid*`) attributes when true.
        #[serde(default)]
        strip_rsids: bool,
    },
    /// Insert an auto-updating Zotero bibliography field and sync custom document preferences.
    CiteBibInit {
        /// Optional paragraph selector or heading anchor after which to insert the bibliography.
        #[serde(default)]
        after: Option<String>,
        /// Optional CSL style identifier or URL for `ZOTERO_PREF_*` sync.
        #[serde(default)]
        style: Option<String>,
    },
    /// Edit an existing Zotero CSL citation field (append/remove items or update CSL attributes).
    CiteEdit {
        /// Citation field identifier (`citationID` or field index).
        field: String,
        /// Zotero item keys, DOIs, or BibTeX keys to append to the citation field.
        #[serde(default)]
        append_keys: Vec<String>,
        /// Zotero item keys or IDs to remove from the citation field.
        #[serde(default)]
        remove_keys: Vec<String>,
        /// Page/section locator value to apply.
        #[serde(default)]
        locator: Option<String>,
        /// CSL locator label type (e.g. `page`, `figure`).
        #[serde(default)]
        label: Option<String>,
        /// Text prefix to set on the citation item.
        #[serde(default)]
        prefix: Option<String>,
        /// Text suffix to set on the citation item.
        #[serde(default)]
        suffix: Option<String>,
        /// Suppress author display in author-year citation styles.
        #[serde(default, alias = "suppress-author")]
        suppress_author: bool,
        /// Per-item CSL specification objects to append.
        #[serde(default)]
        #[schemars(with = "Option<Vec<crate::mcp_schema::JsonObject>>")]
        item_specs: Option<serde_json::Value>,
        /// Per-item CSL attribute patch objects to update existing items in place.
        #[serde(default)]
        #[schemars(with = "Option<Vec<crate::mcp_schema::JsonObject>>")]
        update_attrs: Option<serde_json::Value>,
        /// Path to local Zotero SQLite database (`zotero.sqlite`).
        #[serde(default)]
        db: Option<PathBuf>,
        /// Path to external `.bib`, `.ris`, or CSL-JSON bibliography file.
        #[serde(default)]
        bib: Option<PathBuf>,
    },
    /// Synchronize visible Zotero citation preview text and optional bibliography preview.
    CiteSyncPreview {
        /// Built-in preview style mode (`nature`, `author-year`, `gbt7714-numeric`, `gbt7714-author-year`, `ieee`, `apa7`).
        #[serde(default)]
        style_mode: Option<String>,
        /// Also regenerate the `ADDIN ZOTERO_BIBL` bibliography preview block.
        #[serde(default)]
        with_bib: bool,
    },
    /// Insert a hard page break immediately after a target paragraph.
    FormatPageBreak {
        /// Target paragraph selector (`p10`, `id:<paraId>`, or `bm:<bookmark>`) after which to break.
        after: String,
    },
    /// Wrap a paragraph range in landscape page-orientation section breaks.
    FormatLandscape {
        /// Paragraph range to place in landscape orientation (e.g. `p5..p12`).
        range: String,
    },
    /// Configure section page numbering format, restart number, and different-first-page flag.
    FormatPageNum {
        /// 0-based section index (default 0).
        #[serde(default)]
        section: usize,
        /// Page number format (`decimal`, `lowerRoman`, `upperRoman`, `lowerLetter`, `upperLetter`).
        #[serde(default)]
        format: Option<String>,
        /// Starting page number when restarting page numbering in this section.
        #[serde(default)]
        restart: Option<u32>,
        /// Enable or disable different first-page header/footer (`<w:titlePg/>`).
        #[serde(default)]
        title_pg: Option<bool>,
    },
    /// Update a style definition in `word/styles.xml` and optionally apply it to a paragraph range.
    FormatStyleSet {
        /// Target OOXML style ID (e.g. `Normal`, `Heading1`).
        style_id: String,
        /// Optional paragraph range to assign `style_id` to.
        #[serde(default)]
        range: Option<String>,
        /// Latin font family name.
        #[serde(default)]
        font: Option<String>,
        /// East Asian font family name.
        #[serde(default)]
        east_asia: Option<String>,
        /// Font size in points or Chinese size keyword (e.g. `12pt`, `10.5`).
        #[serde(default)]
        size: Option<String>,
        /// Set or clear bold style formatting.
        #[serde(default)]
        bold: Option<bool>,
        /// Set or clear italic style formatting.
        #[serde(default)]
        italic: Option<bool>,
        /// Hex RGB text color.
        #[serde(default)]
        color: Option<String>,
        /// Paragraph alignment (`left`, `center`, `right`, `both`).
        #[serde(default)]
        align: Option<String>,
    },
    /// Clear direct run/paragraph formatting overrides across a paragraph range.
    FormatClear {
        /// Paragraph range to clear direct formatting from (e.g. `p0..p20`).
        range: String,
    },
    /// Insert a native Word Table of Contents (`toc`), Table of Figures (`tof`), or List of Tables (`lot`) field.
    FormatToc {
        /// Field kind (`toc`, `tof`, `lot`; default `toc`).
        #[serde(default = "default_toc_kind")]
        kind: String,
        /// Optional paragraph selector after which to insert the field.
        #[serde(default)]
        after: Option<String>,
        /// Optional heading title placed above the TOC/TOF/LOT field.
        #[serde(default)]
        title: Option<String>,
    },
    /// Merge a rectangular range of cells `(r1, c1)..=(r2, c2)` in a table.
    TableMerge {
        /// 0-based table index (default 0).
        #[serde(default)]
        table: usize,
        /// 0-based start row index.
        r1: usize,
        /// 0-based start column index.
        c1: usize,
        /// 0-based end row index (inclusive).
        r2: usize,
        /// 0-based end column index (inclusive).
        c2: usize,
    },
    /// Split a previously merged cell at `(row, col)` back into individual cells.
    TableSplit {
        /// 0-based table index (default 0).
        #[serde(default)]
        table: usize,
        /// 0-based row index of the merged cell.
        row: usize,
        /// 0-based column index of the merged cell.
        col: usize,
    },
    /// Set explicit column widths for a table in twips or percentages.
    TableWidths {
        /// 0-based table index (default 0).
        #[serde(default)]
        table: usize,
        /// Column widths in twips (or percentage values when `percent` is true).
        widths: Vec<u32>,
        /// Interpret `widths` as percentages rather than twips when true.
        #[serde(default)]
        percent: bool,
    },
    /// Configure row/cell/table properties such as header repeat, shading, alignment, and cell margins.
    TableProps {
        /// 0-based table index (default 0).
        #[serde(default)]
        table: usize,
        /// Target 0-based row indices as an integer array or range string (e.g. `"0-2"`, `"0,2-4"`).
        #[serde(default, deserialize_with = "deserialize_opt_usize_list")]
        #[schemars(with = "Option<crate::mcp_schema::UsizeListOrRange>")]
        rows: Option<Vec<usize>>,
        /// Target 0-based column indices as an integer array or range string (e.g. `"0-3"`).
        #[serde(default, deserialize_with = "deserialize_opt_usize_list")]
        #[schemars(with = "Option<crate::mcp_schema::UsizeListOrRange>")]
        cols: Option<Vec<usize>>,
        /// Mark targeted rows as repeating table header rows (`<w:tblHeader/>`).
        #[serde(default)]
        tbl_header: Option<bool>,
        /// Prevent targeted rows from splitting across page boundaries (`<w:cantSplit/>`).
        #[serde(default)]
        cant_split: Option<bool>,
        /// Hex RGB cell fill shading color (e.g. `F2F2F2`).
        #[serde(default)]
        shading: Option<String>,
        /// Cell vertical alignment (`top`, `center`, `bottom`).
        #[serde(default)]
        v_align: Option<String>,
        /// Cell horizontal alignment (`left`, `center`, `right`).
        #[serde(default)]
        h_align: Option<String>,
        /// Optional table border/layout preset (`three-line`, `apa`, `ieee`, `grid`).
        #[serde(default)]
        preset: Option<String>,
        /// Uniform cell padding margin in twips.
        #[serde(default)]
        margin: Option<u32>,
        /// Top cell padding margin in twips.
        #[serde(default)]
        margin_top: Option<u32>,
        /// Bottom cell padding margin in twips.
        #[serde(default)]
        margin_bottom: Option<u32>,
        /// Left cell padding margin in twips.
        #[serde(default)]
        margin_left: Option<u32>,
        /// Right cell padding margin in twips.
        #[serde(default)]
        margin_right: Option<u32>,
        /// Enable or disable cell fit-text (`<w:tcFitText/>`).
        #[serde(default)]
        fit_text: Option<bool>,
        /// Emit OOXML `<w:tblPrChange>`/`<w:tcPrChange>`/`<w:trPrChange>` property Track Changes (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
        /// Optional Track Changes author override for this op when `track=true`.
        #[serde(default)]
        author: Option<String>,
    },
    /// Insert a native Word bulleted, decimal, or outline list after an anchor paragraph.
    ListAdd {
        /// List numbering kind (`bullet`, `decimal`, `outline`; default `bullet`).
        #[serde(default = "default_bullet_kind")]
        kind: String,
        /// Optional paragraph selector after which to insert the list.
        #[serde(default)]
        after: Option<String>,
        /// Ordered list item text entries (prefix with leading spaces/tabs for nested levels).
        items: Vec<String>,
    },
    /// Split the document into standalone `.docx` files by heading level, section, or explicit ranges.
    Split {
        /// Destination directory for generated `.docx` part files.
        out_dir: PathBuf,
        /// Automatic split boundary mode (`heading1`, `heading2`, `section`).
        #[serde(default)]
        by: Option<String>,
        /// Explicit comma-separated paragraph ranges to extract (e.g. `p0..p10,p11..p25`).
        #[serde(default)]
        ranges: Option<String>,
        /// Filename prefix for output `.docx` files.
        #[serde(default)]
        prefix: Option<String>,
        /// Overwrite existing files in `out_dir` when true.
        #[serde(default)]
        force: bool,
    },
    /// Parse Markdown content or a Markdown file and insert native OOXML blocks via `PatchSet`.
    AppendMd {
        /// Inline Markdown content to convert and insert.
        #[serde(default)]
        md: Option<String>,
        /// Path to a Markdown file to convert and insert.
        #[serde(default)]
        md_file: Option<PathBuf>,
        /// Optional base directory for resolving relative local Markdown image paths (checked against MCP sandbox).
        #[serde(default)]
        resource_dir: Option<PathBuf>,
        /// Optional paragraph selector after which to insert the Markdown blocks.
        #[serde(default)]
        after: Option<String>,
        /// Record inserted blocks as Track Changes (overrides batch default).
        #[serde(default)]
        track: Option<bool>,
    },
    /// Update `docProps/core.xml`, `docProps/app.xml`, and non-Zotero `docProps/custom.xml` metadata.
    MetaSet {
        /// Document title (`dc:title`).
        #[serde(default)]
        title: Option<String>,
        /// Document author/creator (`dc:creator`).
        #[serde(default)]
        creator: Option<String>,
        /// Document subject (`dc:subject`).
        #[serde(default)]
        subject: Option<String>,
        /// Document description/abstract (`dc:description`).
        #[serde(default)]
        description: Option<String>,
        /// Document keywords (`cp:keywords`).
        #[serde(default)]
        keywords: Option<String>,
        /// Document category (`cp:category`).
        #[serde(default)]
        category: Option<String>,
        /// Last modified by author (`cp:lastModifiedBy`).
        #[serde(default)]
        last_modified_by: Option<String>,
        /// Company name (`app:Company`).
        #[serde(default)]
        company: Option<String>,
        /// Manager name (`app:Manager`).
        #[serde(default)]
        manager: Option<String>,
        /// Key-value object of non-Zotero custom properties (`docProps/custom.xml`).
        #[serde(default)]
        #[schemars(with = "Option<crate::mcp_schema::JsonObject>")]
        custom: Option<serde_json::Value>,
    },
    /// Create or update a per-section header or footer with optional `PAGE`/`NUMPAGES`/`STYLEREF` fields.
    HeaderFooterSet {
        /// 0-based section index (default 0).
        #[serde(default)]
        section: usize,
        /// Target slot (`header` or `footer`).
        slot: String,
        /// Header/footer variant (`default`, `first`, `even`; default `default`).
        #[serde(default = "default_hf_kind")]
        kind: String,
        /// Text content (supports `{{PAGE}}`, `{{NUMPAGES}}`, and `{{STYLEREF:...}}` tokens).
        #[serde(default)]
        text: Option<String>,
        /// Paragraph alignment (`left`, `center`, `right`, `both`).
        #[serde(default)]
        align: Option<String>,
        /// Append a native Word `PAGE` field when true.
        #[serde(default)]
        page_num: bool,
        /// Append a native Word `NUMPAGES` field when true.
        #[serde(default)]
        num_pages: bool,
        /// Insert a native Word `STYLEREF` field referencing the given style name.
        #[serde(default)]
        style_ref: Option<String>,
        /// Enable or disable different first-page header/footer (`<w:titlePg/>`) on this section.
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

const EMPTY_DOC_RELS_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogicalPara {
    Base(usize),
    PendingInserted,
}

#[derive(Debug, Default)]
struct CachedSidecar {
    loaded: bool,
    xml: Option<String>,
    dirty: bool,
}

impl CachedSidecar {
    fn get_or_load(&mut self, pkg: &DocxPackage, part: &str) -> Result<Option<&str>, String> {
        if !self.loaded {
            self.xml = if pkg.has_part(part) {
                Some(pkg.read_part_string(part).map_err(|e| e.to_string())?)
            } else {
                None
            };
            self.loaded = true;
        }
        Ok(self.xml.as_deref())
    }

    fn set(&mut self, xml: String) {
        self.xml = Some(xml);
        self.loaded = true;
        self.dirty = true;
    }

    fn write_if_dirty(&mut self, pkg: &mut DocxPackage, part: &str) {
        if self.dirty {
            if let Some(ref xml) = self.xml {
                pkg.set_part_string(part, xml);
            }
            self.dirty = false;
        }
    }
}

#[derive(Debug, Default)]
struct SidecarCache {
    comments: CachedSidecar,
    comments_ext: CachedSidecar,
    comments_ids: CachedSidecar,
    comments_extensible: CachedSidecar,
    footnotes: CachedSidecar,
    endnotes: CachedSidecar,
    doc_rels: CachedSidecar,
    content_types: CachedSidecar,
    comment_alloc: Option<CommentAllocState>,
    next_footnote_id: Option<u64>,
    next_endnote_id: Option<u64>,
    next_rel_id: Option<usize>,
    comments_registered_ct: bool,
    comments_registered_rels: bool,
    footnotes_registered_ct: bool,
    footnotes_registered_rels: bool,
    endnotes_registered_ct: bool,
    endnotes_registered_rels: bool,
}

impl SidecarCache {
    fn sync_to_package(&mut self, pkg: &mut DocxPackage) {
        self.comments.write_if_dirty(pkg, "word/comments.xml");
        self.comments_ext
            .write_if_dirty(pkg, "word/commentsExtended.xml");
        self.comments_ids
            .write_if_dirty(pkg, "word/commentsIds.xml");
        self.comments_extensible
            .write_if_dirty(pkg, "word/commentsExtensible.xml");
        self.footnotes.write_if_dirty(pkg, "word/footnotes.xml");
        self.endnotes.write_if_dirty(pkg, "word/endnotes.xml");
        self.doc_rels
            .write_if_dirty(pkg, "word/_rels/document.xml.rels");
        self.content_types
            .write_if_dirty(pkg, "[Content_Types].xml");
    }

    fn sync_comment_sidecars_and_invalidate(&mut self, pkg: &mut DocxPackage) {
        self.comments.write_if_dirty(pkg, "word/comments.xml");
        self.comments_ext
            .write_if_dirty(pkg, "word/commentsExtended.xml");
        self.comments_ids
            .write_if_dirty(pkg, "word/commentsIds.xml");
        self.comments_extensible
            .write_if_dirty(pkg, "word/commentsExtensible.xml");
        self.comments = CachedSidecar::default();
        self.comments_ext = CachedSidecar::default();
        self.comments_ids = CachedSidecar::default();
        self.comments_extensible = CachedSidecar::default();
        self.comment_alloc = None;
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Owns the active `word/document.xml` buffer, its cached [`DocumentIndex`],
/// pending disjoint [`PatchSet`], dirty-target sets, logical paragraph-index map,
/// cached sidecar XML parts, and monotonic Track Changes `w:id` counter across
/// a `wordx batch` execution.
struct BatchDocSession {
    doc_xml: Option<String>,
    index: Option<DocumentIndex>,
    pending_patches: PatchSet,
    logical_paras: Vec<LogicalPara>,
    pending_insert_offsets: HashSet<usize>,
    dirty_paras: HashSet<usize>,
    dirty_tables: HashSet<usize>,
    tables_with_dirty_paras: HashSet<usize>,
    has_dirty_text_edits: bool,
    has_dirty_style_edits: bool,
    has_structural_para_edits: bool,
    has_dirty_table_structure: bool,
    next_rev_id: u64,
    needs_math_ns: bool,
    synced_to_pkg: bool,
    sidecars: SidecarCache,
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
            logical_paras: Vec::new(),
            pending_insert_offsets: HashSet::new(),
            dirty_paras: HashSet::new(),
            dirty_tables: HashSet::new(),
            tables_with_dirty_paras: HashSet::new(),
            has_dirty_text_edits: false,
            has_dirty_style_edits: false,
            has_structural_para_edits: false,
            has_dirty_table_structure: false,
            next_rev_id: 0,
            needs_math_ns: false,
            synced_to_pkg: true,
            sidecars: SidecarCache::default(),
            stats: BatchSessionStats::default(),
        }
    }

    fn has_dirty_targets(&self) -> bool {
        !self.dirty_paras.is_empty()
            || !self.dirty_tables.is_empty()
            || self.has_structural_para_edits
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
            self.logical_paras = (0..idx.paragraphs.len()).map(LogicalPara::Base).collect();
            self.has_structural_para_edits = false;
            self.pending_insert_offsets.clear();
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

    fn mark_table_ancestors_dirty(
        tables_with_dirty_paras: &mut HashSet<usize>,
        idx: &DocumentIndex,
        mut t_idx: usize,
    ) {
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

    fn mark_para_dirty_in_sets(
        dirty_paras: &mut HashSet<usize>,
        tables_with_dirty_paras: &mut HashSet<usize>,
        idx: &DocumentIndex,
        p_idx: usize,
    ) {
        dirty_paras.insert(p_idx);
        if let Some(t_idx) = idx.paragraphs.get(p_idx).and_then(|p| p.table_idx) {
            Self::mark_table_ancestors_dirty(tables_with_dirty_paras, idx, t_idx);
        }
    }

    fn clear_dirty_tracking(&mut self) {
        self.dirty_paras.clear();
        self.dirty_tables.clear();
        self.tables_with_dirty_paras.clear();
        self.pending_insert_offsets.clear();
        self.has_dirty_text_edits = false;
        self.has_dirty_style_edits = false;
        self.has_structural_para_edits = false;
        self.has_dirty_table_structure = false;
        self.needs_math_ns = false;
    }

    fn flush_patches(&mut self) -> Result<(), String> {
        if self.pending_patches.is_empty() {
            self.clear_dirty_tracking();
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
        self.logical_paras.clear();
        self.pending_patches = PatchSet::new();
        self.clear_dirty_tracking();
        self.synced_to_pkg = false;
        self.stats.flush_count += 1;
        Ok(())
    }

    fn replace_doc_xml(&mut self, updated: String) {
        self.doc_xml = Some(updated);
        self.index = None;
        self.logical_paras.clear();
        self.clear_dirty_tracking();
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
        self.sidecars.sync_to_package(pkg);
        Ok(())
    }

    fn invalidate_after_pkg_mutation(&mut self) {
        self.doc_xml = None;
        self.index = None;
        self.logical_paras.clear();
        self.pending_patches = PatchSet::new();
        self.clear_dirty_tracking();
        self.next_rev_id = 0;
        self.synced_to_pkg = true;
        self.sidecars.clear();
    }

    /// Resolves `selector` against the logical paragraph map, flushing `pending_patches`
    /// and rebuilding `DocumentIndex` whenever the target is `PendingInserted`, conflicts
    /// with a dirty paragraph/table, or uses an anchor invalidated by pending edits.
    ///
    /// Returns `(logical_idx, base_idx)` where `base_idx` indexes into `self.index`.
    fn resolve_logical_para_for_edit(
        &mut self,
        pkg: &DocxPackage,
        selector: &ParaSelector,
    ) -> Result<(usize, usize), String> {
        if self.has_dirty_table_structure
            || (matches!(selector, ParaSelector::Anchor(_)) && self.has_dirty_targets())
        {
            self.flush_patches()?;
        }
        self.ensure_index(pkg)?;

        enum Resolution {
            Ready(usize, usize),
            NeedsFlush,
        }

        let res = {
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            match selector {
                ParaSelector::Index(logical_idx) => {
                    match self.logical_paras.get(*logical_idx).copied() {
                        Some(LogicalPara::Base(base_idx)) => {
                            if self.para_conflicts(idx, base_idx) {
                                Resolution::NeedsFlush
                            } else {
                                Resolution::Ready(*logical_idx, base_idx)
                            }
                        }
                        Some(LogicalPara::PendingInserted) => Resolution::NeedsFlush,
                        None => {
                            if self.has_structural_para_edits {
                                Resolution::NeedsFlush
                            } else {
                                let p =
                                    resolve_paragraph(idx, selector).map_err(|e| e.to_string())?;
                                Resolution::Ready(p.index, p.index)
                            }
                        }
                    }
                }
                ParaSelector::Anchor(_) => {
                    let p = resolve_paragraph(idx, selector).map_err(|e| e.to_string())?;
                    Resolution::Ready(p.index, p.index)
                }
                ParaSelector::ParaId(_) | ParaSelector::Bookmark(_) => {
                    match resolve_paragraph(idx, selector) {
                        Ok(p) => {
                            let logical_idx = self
                                .logical_paras
                                .iter()
                                .position(|&lp| lp == LogicalPara::Base(p.index));
                            match logical_idx {
                                Some(li) if !self.para_conflicts(idx, p.index) => {
                                    Resolution::Ready(li, p.index)
                                }
                                _ => Resolution::NeedsFlush,
                            }
                        }
                        Err(e) => {
                            if self.has_structural_para_edits {
                                Resolution::NeedsFlush
                            } else {
                                return Err(e.to_string());
                            }
                        }
                    }
                }
            }
        };

        match res {
            Resolution::Ready(li, bi) => Ok((li, bi)),
            Resolution::NeedsFlush => {
                self.flush_patches()?;
                self.ensure_index(pkg)?;
                let idx = self
                    .index
                    .as_ref()
                    .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
                let p = resolve_paragraph(idx, selector).map_err(|e| e.to_string())?;
                Ok((p.index, p.index))
            }
        }
    }

    fn prepare_table_edit(&mut self, pkg: &DocxPackage, table: usize) -> Result<(), String> {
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
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_scope_base_indices(
        &mut self,
        pkg: &DocxPackage,
        all: bool,
        include_tables: bool,
        range: Option<&str>,
        para: Option<&str>,
        anchor: Option<&str>,
        style: Option<&str>,
    ) -> Result<Vec<usize>, String> {
        if self.has_dirty_table_structure {
            self.flush_patches()?;
        }
        self.ensure_index(pkg)?;
        let scope = build_para_scope(
            self.logical_paras.len(),
            all,
            include_tables,
            range,
            para,
            anchor,
            style,
        )?;
        if (scope_has_anchor(&scope) && self.has_dirty_targets())
            || (matches!(scope, ParaScope::Style(_)) && self.has_dirty_style_edits)
            || (matches!(scope, ParaScope::All { .. }) && self.has_structural_para_edits)
        {
            self.flush_patches()?;
            self.ensure_index(pkg)?;
        }
        let mapped: Option<Vec<usize>> = if !self.has_structural_para_edits {
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            let indices = resolve_scope(idx, &scope).map_err(|e| e.to_string())?;
            if indices.iter().any(|&p_idx| self.para_conflicts(idx, p_idx)) {
                None
            } else {
                Some(indices)
            }
        } else {
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            let logical_targets: Option<Vec<usize>> = match &scope {
                ParaScope::Range(s, e) => {
                    let mut out = Vec::with_capacity(e.saturating_sub(*s));
                    let mut ok = true;
                    for li in *s..(*e).min(self.logical_paras.len()) {
                        match self.logical_paras[li] {
                            LogicalPara::Base(bi) if !self.para_conflicts(idx, bi) => out.push(bi),
                            _ => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    ok.then_some(out)
                }
                ParaScope::Single(ParaSelector::Index(li)) => {
                    match self.logical_paras.get(*li).copied() {
                        Some(LogicalPara::Base(bi)) if !self.para_conflicts(idx, bi) => {
                            Some(vec![bi])
                        }
                        _ => None,
                    }
                }
                ParaScope::List(sels) => {
                    let mut out = Vec::with_capacity(sels.len());
                    let mut ok = true;
                    for s in sels {
                        if let ParaSelector::Index(li) = s
                            && let Some(LogicalPara::Base(bi)) =
                                self.logical_paras.get(*li).copied()
                            && !self.para_conflicts(idx, bi)
                        {
                            out.push(bi);
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    ok.then_some(out)
                }
                _ => None,
            };
            logical_targets
        };

        match mapped {
            Some(indices) => Ok(indices),
            None => {
                self.flush_patches()?;
                self.ensure_index(pkg)?;
                let idx = self
                    .index
                    .as_ref()
                    .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
                let refreshed_scope = build_para_scope(
                    idx.paragraphs.len(),
                    all,
                    include_tables,
                    range,
                    para,
                    anchor,
                    style,
                )?;
                resolve_scope(idx, &refreshed_scope).map_err(|e| e.to_string())
            }
        }
    }

    fn with_synced_package<T, F>(
        &mut self,
        pkg: &mut DocxPackage,
        step_idx: usize,
        op_name: &str,
        f: F,
    ) -> Result<T, String>
    where
        F: FnOnce(&mut DocxPackage) -> Result<T, String>,
    {
        self.sync_to_package(pkg)
            .map_err(|e| format!("op[{step_idx}] {op_name}: {e}"))?;
        let res = f(pkg)?;
        self.invalidate_after_pkg_mutation();
        Ok(res)
    }

    fn with_doc_xml_mutation<T, E, F>(&mut self, pkg: &DocxPackage, mutate: F) -> Result<T, String>
    where
        E: std::fmt::Display,
        F: FnOnce(&str) -> Result<(String, T), E>,
    {
        self.flush_patches()?;
        let doc_xml = self.ensure_doc_xml(pkg)?;
        let (updated, rep) = mutate(doc_xml).map_err(|e| e.to_string())?;
        self.replace_doc_xml(updated);
        Ok(rep)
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
        let (logical_idx, base_idx) = self.resolve_logical_para_for_edit(pkg, selector)?;
        let doc_xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())?;
        let idx = self
            .index
            .as_ref()
            .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
        let (mut rep, needs_math_ns) = edit_replace_text_into_patches(
            doc_xml,
            idx,
            &ParaSelector::Index(base_idx),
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
            base_idx,
        );
        rep.base.para_idx = logical_idx;
        Ok(rep)
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_insert_paragraph(
        &mut self,
        pkg: &DocxPackage,
        selector: &ParaSelector,
        before: bool,
        text: &str,
        opts: &EditOptions,
    ) -> Result<EditReport, String> {
        let (mut logical_idx, mut base_idx) = self.resolve_logical_para_for_edit(pkg, selector)?;
        let target_offset = {
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            let para = &idx.paragraphs[base_idx];
            if before {
                para.span.start
            } else {
                para.span.end
            }
        };
        if self.pending_insert_offsets.contains(&target_offset) {
            self.flush_patches()?;
            let (li, bi) = self.resolve_logical_para_for_edit(pkg, selector)?;
            logical_idx = li;
            base_idx = bi;
        }
        let doc_xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())?;
        let idx = self
            .index
            .as_ref()
            .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
        let (mut rep, needs_math_ns, insert_offset) = edit_insert_paragraph_into_patches(
            doc_xml,
            idx,
            &ParaSelector::Index(base_idx),
            before,
            text,
            opts,
            &mut self.pending_patches,
            &mut self.next_rev_id,
        )
        .map_err(|e| e.to_string())?;
        self.needs_math_ns |= needs_math_ns;
        self.pending_insert_offsets.insert(insert_offset);
        let insert_pos = if before { logical_idx } else { logical_idx + 1 };
        self.logical_paras
            .insert(insert_pos, LogicalPara::PendingInserted);
        self.has_structural_para_edits = true;
        self.has_dirty_text_edits = true;
        self.has_dirty_style_edits = true;
        if let Some(t_idx) = idx.paragraphs[base_idx].table_idx {
            Self::mark_table_ancestors_dirty(&mut self.tables_with_dirty_paras, idx, t_idx);
        }
        rep.para_idx = logical_idx;
        Ok(rep)
    }

    fn apply_delete_paragraph(
        &mut self,
        pkg: &DocxPackage,
        selector: &ParaSelector,
        opts: &EditOptions,
    ) -> Result<EditReport, String> {
        let (mut logical_idx, mut base_idx) = self.resolve_logical_para_for_edit(pkg, selector)?;
        if !opts.track_changes {
            let needs_table_flush = {
                let idx = self
                    .index
                    .as_ref()
                    .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
                idx.paragraphs[base_idx]
                    .table_idx
                    .is_some_and(|t_idx| self.table_conflicts(idx, t_idx))
            };
            if needs_table_flush {
                self.flush_patches()?;
                let (li, bi) = self.resolve_logical_para_for_edit(pkg, selector)?;
                logical_idx = li;
                base_idx = bi;
            }
        }
        let doc_xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())?;
        let idx = self
            .index
            .as_ref()
            .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
        let mut rep = edit_delete_paragraph_into_patches(
            doc_xml,
            idx,
            &ParaSelector::Index(base_idx),
            opts,
            &mut self.pending_patches,
            &mut self.next_rev_id,
        )
        .map_err(|e| e.to_string())?;
        Self::mark_para_dirty_in_sets(
            &mut self.dirty_paras,
            &mut self.tables_with_dirty_paras,
            idx,
            base_idx,
        );
        if !opts.track_changes {
            self.logical_paras.remove(logical_idx);
            self.has_structural_para_edits = true;
        }
        self.has_dirty_text_edits = true;
        self.has_dirty_style_edits = true;
        rep.para_idx = logical_idx;
        Ok(rep)
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_comments_add(
        &mut self,
        pkg: &DocxPackage,
        para: Option<&str>,
        anchor: Option<&str>,
        target_text: Option<&str>,
        text: &str,
        author: &str,
        initials: Option<&str>,
        reply_to: Option<&str>,
    ) -> Result<AddCommentPatchResult, String> {
        let selector = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
        let (logical_idx, base_idx) = self.resolve_logical_para_for_edit(pkg, &selector)?;

        let existing_comments = self
            .sidecars
            .comments
            .get_or_load(pkg, "word/comments.xml")?
            .map(str::to_string);
        let existing_ext = self
            .sidecars
            .comments_ext
            .get_or_load(pkg, "word/commentsExtended.xml")?
            .map(str::to_string);
        let existing_ids = self
            .sidecars
            .comments_ids
            .get_or_load(pkg, "word/commentsIds.xml")?
            .map(str::to_string);
        let existing_extensible = self
            .sidecars
            .comments_extensible
            .get_or_load(pkg, "word/commentsExtensible.xml")?
            .map(str::to_string);

        if self.sidecars.comment_alloc.is_none() {
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            let state = CommentAllocState::from_parts(
                idx,
                existing_comments.as_deref(),
                existing_ext.as_deref(),
                existing_ids.as_deref(),
                existing_extensible.as_deref(),
            )
            .map_err(|e| e.to_string())?;
            self.sidecars.comment_alloc = Some(state);
        }

        let doc_xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())?;
        let idx = self
            .index
            .as_ref()
            .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
        let alloc_state = self
            .sidecars
            .comment_alloc
            .as_mut()
            .ok_or_else(|| "missing comment allocation state".to_string())?;

        let mut res = add_comment_into_patches(
            doc_xml,
            idx,
            existing_comments.as_deref(),
            existing_ext.as_deref(),
            existing_ids.as_deref(),
            existing_extensible.as_deref(),
            &ParaSelector::Index(base_idx),
            None,
            target_text,
            text,
            author,
            initials,
            reply_to,
            None,
            &mut self.pending_patches,
            alloc_state,
            &mut self.next_rev_id,
        )
        .map_err(|e| e.to_string())?;

        Self::mark_para_dirty_in_sets(
            &mut self.dirty_paras,
            &mut self.tables_with_dirty_paras,
            idx,
            base_idx,
        );
        self.sidecars.comments.set(res.updated_comments_xml.clone());
        if let Some(ref xml) = res.updated_comments_ext_xml {
            self.sidecars.comments_ext.set(xml.clone());
        }
        if let Some(ref xml) = res.updated_comments_ids_xml {
            self.sidecars.comments_ids.set(xml.clone());
        }
        if let Some(ref xml) = res.updated_comments_extensible_xml {
            self.sidecars.comments_extensible.set(xml.clone());
        }

        if !self.sidecars.comments_registered_ct {
            if let Some(ct) = self
                .sidecars
                .content_types
                .get_or_load(pkg, "[Content_Types].xml")?
            {
                let (ct2, changed) =
                    ensure_comments_in_content_types(ct).map_err(|e| e.to_string())?;
                if changed {
                    self.sidecars.content_types.set(ct2);
                }
            }
            self.sidecars.comments_registered_ct = true;
        }
        if !self.sidecars.comments_registered_rels {
            if let Some(rels) = self
                .sidecars
                .doc_rels
                .get_or_load(pkg, "word/_rels/document.xml.rels")?
            {
                let (rels2, changed) = ensure_comments_in_rels(rels).map_err(|e| e.to_string())?;
                if changed {
                    self.sidecars.doc_rels.set(rels2);
                    self.sidecars.next_rel_id = None;
                }
            }
            self.sidecars.comments_registered_rels = true;
        }

        res.para_idx = logical_idx;
        Ok(res)
    }

    fn apply_link_add(
        &mut self,
        pkg: &DocxPackage,
        para: Option<&str>,
        anchor: Option<&str>,
        target_text: &str,
        url: &str,
    ) -> Result<AddHyperlinkPatchResult, String> {
        let selector = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
        let (logical_idx, base_idx) = self.resolve_logical_para_for_edit(pkg, &selector)?;

        let rels_xml = match self
            .sidecars
            .doc_rels
            .get_or_load(pkg, "word/_rels/document.xml.rels")?
        {
            Some(existing) => existing.to_string(),
            None => EMPTY_DOC_RELS_XML.to_string(),
        };
        if self.sidecars.next_rel_id.is_none() {
            let max_id = max_rel_id_in_rels(&rels_xml).map_err(|e| e.to_string())?;
            self.sidecars.next_rel_id = Some(max_id + 1);
        }

        let doc_xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())?;
        let idx = self
            .index
            .as_ref()
            .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
        let mut res = add_hyperlink_into_patches(
            doc_xml,
            idx,
            &rels_xml,
            &ParaSelector::Index(base_idx),
            target_text,
            url,
            &mut self.pending_patches,
            self.sidecars.next_rel_id.as_mut(),
            &mut self.next_rev_id,
        )
        .map_err(|e| e.to_string())?;

        Self::mark_para_dirty_in_sets(
            &mut self.dirty_paras,
            &mut self.tables_with_dirty_paras,
            idx,
            base_idx,
        );
        self.sidecars.doc_rels.set(res.updated_rels_xml.clone());
        res.para_idx = logical_idx;
        Ok(res)
    }

    fn apply_footnote_add(
        &mut self,
        pkg: &DocxPackage,
        para: Option<&str>,
        anchor: Option<&str>,
        after: Option<&str>,
        text: &str,
        endnote: bool,
    ) -> Result<AddNotePatchResult, String> {
        let kind = if endnote {
            NoteKind::Endnote
        } else {
            NoteKind::Footnote
        };
        let selector = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
        let (logical_idx, base_idx) = self.resolve_logical_para_for_edit(pkg, &selector)?;

        let existing_notes = if endnote {
            self.sidecars
                .endnotes
                .get_or_load(pkg, kind.part_path())?
                .map(str::to_string)
        } else {
            self.sidecars
                .footnotes
                .get_or_load(pkg, kind.part_path())?
                .map(str::to_string)
        };

        let doc_xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())?;
        let next_id_slot = if endnote {
            &mut self.sidecars.next_endnote_id
        } else {
            &mut self.sidecars.next_footnote_id
        };
        if next_id_slot.is_none() {
            let max_id =
                max_note_id(doc_xml, existing_notes.as_deref(), kind).map_err(|e| e.to_string())?;
            *next_id_slot = Some(max_id + 1);
        }

        let idx = self
            .index
            .as_ref()
            .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
        let mut res = add_note_into_patches(
            doc_xml,
            idx,
            existing_notes.as_deref(),
            &ParaSelector::Index(base_idx),
            after,
            text,
            kind,
            &mut self.pending_patches,
            next_id_slot.as_mut(),
        )
        .map_err(|e| e.to_string())?;

        Self::mark_para_dirty_in_sets(
            &mut self.dirty_paras,
            &mut self.tables_with_dirty_paras,
            idx,
            base_idx,
        );
        if endnote {
            self.sidecars.endnotes.set(res.updated_notes_xml.clone());
        } else {
            self.sidecars.footnotes.set(res.updated_notes_xml.clone());
        }

        let ct_flag = if endnote {
            &mut self.sidecars.endnotes_registered_ct
        } else {
            &mut self.sidecars.footnotes_registered_ct
        };
        if !*ct_flag {
            if let Some(raw_ct) = self
                .sidecars
                .content_types
                .get_or_load(pkg, "[Content_Types].xml")?
            {
                let expanded = expand_self_closing_root_tag(raw_ct, "Types");
                let ct_expanded = expanded != raw_ct;
                let (ct2, changed) =
                    ensure_notes_in_content_types(&expanded, kind).map_err(|e| e.to_string())?;
                if changed || ct_expanded {
                    self.sidecars.content_types.set(ct2);
                }
            }
            *ct_flag = true;
        }

        let rels_flag = if endnote {
            &mut self.sidecars.endnotes_registered_rels
        } else {
            &mut self.sidecars.footnotes_registered_rels
        };
        if !*rels_flag {
            let existing_rels = self
                .sidecars
                .doc_rels
                .get_or_load(pkg, "word/_rels/document.xml.rels")?;
            let (rels_base, needs_write_base) = match existing_rels {
                Some(raw) => {
                    let expanded = expand_self_closing_root_tag(raw, "Relationships");
                    let changed = expanded != raw;
                    (expanded, changed)
                }
                None => (EMPTY_DOC_RELS_XML.to_string(), true),
            };
            let (rels2, changed) =
                ensure_notes_in_rels(&rels_base, kind).map_err(|e| e.to_string())?;
            if needs_write_base || changed {
                self.sidecars.doc_rels.set(rels2);
                self.sidecars.next_rel_id = None;
            }
            *rels_flag = true;
        }

        res.para_idx = logical_idx;
        Ok(res)
    }

    fn apply_format_clear(&mut self, pkg: &DocxPackage, range: &str) -> Result<usize, String> {
        if self.has_dirty_table_structure {
            self.flush_patches()?;
        }
        self.ensure_index(pkg)?;
        let (s, e) = parse_range(Some(range), self.logical_paras.len())?;
        let mut target_indices = Vec::with_capacity(e.saturating_sub(s));
        let mut needs_flush = false;
        {
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            for li in s..e {
                match self.logical_paras.get(li).copied() {
                    Some(LogicalPara::Base(bi)) if !self.para_conflicts(idx, bi) => {
                        target_indices.push(bi);
                    }
                    _ => {
                        needs_flush = true;
                        break;
                    }
                }
            }
        }
        let cleared_count = if needs_flush {
            self.flush_patches()?;
            self.ensure_index(pkg)?;
            let idx = self
                .index
                .as_ref()
                .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
            let (rs, re) = parse_range(Some(range), idx.paragraphs.len())?;
            target_indices = (rs..re).collect();
            re.saturating_sub(rs)
        } else {
            e.saturating_sub(s)
        };

        let doc_xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())?;
        let idx = self
            .index
            .as_ref()
            .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
        let modified_paras = clear_direct_formatting_paras_into_patches(
            doc_xml,
            idx,
            &target_indices,
            &mut self.pending_patches,
        )
        .map_err(|err| err.to_string())?;
        for p_idx in modified_paras {
            Self::mark_para_dirty_in_sets(
                &mut self.dirty_paras,
                &mut self.tables_with_dirty_paras,
                idx,
                p_idx,
            );
        }
        Ok(cleared_count)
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
        self.prepare_table_edit(pkg, table)?;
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
        self.has_dirty_table_structure = true;
        self.dirty_tables.insert(table);
        Ok(rep)
    }

    fn apply_table_append_row(
        &mut self,
        pkg: &DocxPackage,
        table: usize,
        cells: &[String],
        opts: &EditOptions,
    ) -> Result<EditReport, String> {
        self.prepare_table_edit(pkg, table)?;
        let doc_xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())?;
        let idx = self
            .index
            .as_ref()
            .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
        let (rep, needs_math_ns) = table_append_row_into_patches(
            doc_xml,
            idx,
            table,
            cells,
            opts,
            &mut self.pending_patches,
            &mut self.next_rev_id,
        )
        .map_err(|e| e.to_string())?;
        self.needs_math_ns |= needs_math_ns;
        self.has_dirty_text_edits = true;
        self.has_dirty_style_edits = true;
        self.has_dirty_table_structure = true;
        self.dirty_tables.insert(table);
        Ok(rep)
    }

    fn apply_table_style(
        &mut self,
        pkg: &DocxPackage,
        table: usize,
        preset: &str,
        track: Option<&FormatTrackOptions>,
    ) -> Result<EditReport, String> {
        let parsed = TablePreset::parse(preset).map_err(|e| e.to_string())?;
        self.prepare_table_edit(pkg, table)?;
        let doc_xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())?;
        let idx = self
            .index
            .as_ref()
            .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
        let mut tracker = track.map(|opts| opts.builder_from_next_id(self.next_rev_id));
        let rep = table_style_preset_into_patches_with_track(
            doc_xml,
            idx,
            table,
            parsed,
            true,
            true,
            &mut self.pending_patches,
            tracker.as_mut(),
        )
        .map_err(|e| e.to_string())?;
        if let Some(t) = tracker {
            self.next_rev_id = t.next_id();
        }
        self.dirty_tables.insert(table);
        Ok(rep)
    }

    fn apply_table_widths(
        &mut self,
        pkg: &DocxPackage,
        table: usize,
        widths: &[u32],
        is_percent: bool,
    ) -> Result<(), String> {
        self.prepare_table_edit(pkg, table)?;
        let doc_xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())?;
        let idx = self
            .index
            .as_ref()
            .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
        table_set_col_widths_in_section_into_patches(
            doc_xml,
            idx,
            table,
            widths,
            is_percent,
            &mut self.pending_patches,
        )
        .map_err(|e| e.to_string())?;
        self.dirty_tables.insert(table);
        Ok(())
    }

    fn apply_table_props(
        &mut self,
        pkg: &DocxPackage,
        table: usize,
        spec: &TablePropsSpec,
        track: Option<&FormatTrackOptions>,
    ) -> Result<EditReport, String> {
        self.prepare_table_edit(pkg, table)?;
        let doc_xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())?;
        let idx = self
            .index
            .as_ref()
            .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
        let mut tracker = track.map(|opts| opts.builder_from_next_id(self.next_rev_id));
        let rep = table_set_props_into_patches_with_track(
            doc_xml,
            idx,
            table,
            spec,
            &mut self.pending_patches,
            tracker.as_mut(),
        )
        .map_err(|e| e.to_string())?;
        if let Some(t) = tracker {
            self.next_rev_id = t.next_id();
        }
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
                self.has_dirty_text_edits = true;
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
            self.has_dirty_text_edits = true;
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
    fn apply_format_scoped<F>(
        &mut self,
        pkg: &DocxPackage,
        all: bool,
        include_tables: bool,
        range: Option<&str>,
        para: Option<&str>,
        anchor: Option<&str>,
        style: Option<&str>,
        marks_style_dirty: bool,
        apply_fn: F,
    ) -> Result<FormatReport, String>
    where
        F: FnOnce(
            &str,
            &DocumentIndex,
            &[usize],
            &mut PatchSet,
            &mut u64,
        ) -> Result<(FormatReport, Vec<usize>), String>,
    {
        let target_indices =
            self.resolve_scope_base_indices(pkg, all, include_tables, range, para, anchor, style)?;
        let doc_xml = self
            .doc_xml
            .as_deref()
            .ok_or_else(|| "missing cached word/document.xml".to_string())?;
        let idx = self
            .index
            .as_ref()
            .ok_or_else(|| "missing cached DocumentIndex".to_string())?;
        let (rep, modified_paras) = apply_fn(
            doc_xml,
            idx,
            &target_indices,
            &mut self.pending_patches,
            &mut self.next_rev_id,
        )?;
        if marks_style_dirty && !modified_paras.is_empty() {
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
        track: Option<&FormatTrackOptions>,
    ) -> Result<FormatReport, String> {
        self.apply_format_scoped(
            pkg,
            all,
            include_tables,
            range,
            para,
            anchor,
            style,
            false,
            |doc_xml, idx, target_indices, patches, next_rev_id| {
                let mut tracker = track.map(|opts| opts.builder_from_next_id(*next_rev_id));
                let res = format_text_into_patches_with_track(
                    doc_xml,
                    idx,
                    target_indices,
                    spec,
                    patches,
                    tracker.as_mut(),
                )
                .map_err(|e| e.to_string())?;
                if let Some(t) = tracker {
                    *next_rev_id = t.next_id();
                }
                Ok(res)
            },
        )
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
        track: Option<&FormatTrackOptions>,
    ) -> Result<FormatReport, String> {
        self.apply_format_scoped(
            pkg,
            all,
            include_tables,
            range,
            para,
            anchor,
            style,
            spec.set_style.is_some(),
            |doc_xml, idx, target_indices, patches, next_rev_id| {
                let mut tracker = track.map(|opts| opts.builder_from_next_id(*next_rev_id));
                let res = format_para_with_clear_tabs_into_patches_with_track(
                    doc_xml,
                    idx,
                    target_indices,
                    spec,
                    false,
                    patches,
                    tracker.as_mut(),
                )
                .map_err(|e| e.to_string())?;
                if let Some(t) = tracker {
                    *next_rev_id = t.next_id();
                }
                Ok(res)
            },
        )
    }
}

fn build_edit_options(
    track_changes: bool,
    author: &str,
    mode: RichMode,
    allow_citation_delete: bool,
    word_diff: bool,
    preserve_heading_props: bool,
) -> EditOptions {
    EditOptions {
        track_changes,
        author: author.to_string(),
        date_iso: None,
        mode,
        allow_citation_delete,
        word_diff,
        preserve_heading_props,
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_insert_paragraph_op(
    session: &mut BatchDocSession,
    pkg: &DocxPackage,
    step_idx: usize,
    op_name: &str,
    before: bool,
    para: Option<&str>,
    anchor: Option<&str>,
    text: &str,
    plain: bool,
    track: Option<bool>,
    preserve_heading_props: bool,
    default_track: bool,
    track_used: &mut bool,
    author: &str,
) -> Result<String, String> {
    let use_track = track.unwrap_or(default_track);
    *track_used |= use_track;
    let selector = ParaSelector::from_args(para, anchor)
        .map_err(|e| format!("op[{step_idx}] {op_name}: {e}"))?;
    let mode = if plain {
        RichMode::Plain
    } else {
        RichMode::Markup
    };
    let opts = build_edit_options(use_track, author, mode, false, true, preserve_heading_props);
    let rep = session
        .apply_insert_paragraph(pkg, &selector, before, text, &opts)
        .map_err(|e| format!("op[{step_idx}] {op_name}: {e}"))?;
    Ok(format!("{op_name} p{}", rep.para_idx))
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
    execute_batch_script_with_sandbox(
        input,
        output,
        script,
        cli_track,
        cli_author,
        config_zotero_db,
        commit,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn execute_batch_script_with_sandbox(
    input: &Path,
    output: Option<&Path>,
    script: BatchScript,
    cli_track: Option<bool>,
    cli_author: &str,
    config_zotero_db: Option<&Path>,
    commit: CommitOptions,
    sandbox: Option<&crate::mcp::McpSandbox>,
) -> Result<BatchSummary, String> {
    let (summary, _stats) = execute_batch_script_with_stats_and_sandbox(
        input,
        output,
        script,
        cli_track,
        cli_author,
        config_zotero_db,
        commit,
        sandbox,
    )?;
    Ok(summary)
}

#[cfg(test)]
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
    execute_batch_script_with_stats_and_sandbox(
        input,
        output,
        script,
        cli_track,
        cli_author,
        config_zotero_db,
        commit,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_batch_script_with_stats_and_sandbox(
    input: &Path,
    output: Option<&Path>,
    script: BatchScript,
    cli_track: Option<bool>,
    cli_author: &str,
    config_zotero_db: Option<&Path>,
    commit: CommitOptions,
    sandbox: Option<&crate::mcp::McpSandbox>,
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
                    base: build_edit_options(
                        use_track,
                        &author,
                        if plain {
                            RichMode::Plain
                        } else {
                            RichMode::Markup
                        },
                        false,
                        word_diff,
                        false,
                    ),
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
                details.push(apply_insert_paragraph_op(
                    &mut session,
                    &pkg,
                    step_idx,
                    "insert_after",
                    false,
                    para.as_deref(),
                    anchor.as_deref(),
                    &text,
                    plain,
                    track,
                    preserve_heading_props,
                    default_track,
                    &mut track_used,
                    &author,
                )?);
            }
            BatchOp::InsertBefore {
                para,
                anchor,
                text,
                plain,
                track,
                preserve_heading_props,
            } => {
                details.push(apply_insert_paragraph_op(
                    &mut session,
                    &pkg,
                    step_idx,
                    "insert_before",
                    true,
                    para.as_deref(),
                    anchor.as_deref(),
                    &text,
                    plain,
                    track,
                    preserve_heading_props,
                    default_track,
                    &mut track_used,
                    &author,
                )?);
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
                let opts = build_edit_options(
                    use_track,
                    &author,
                    RichMode::Plain,
                    allow_citation_delete,
                    true,
                    false,
                );
                let rep = session
                    .apply_delete_paragraph(&pkg, &selector, &opts)
                    .map_err(|e| format!("op[{step_idx}] delete_para: {e}"))?;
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
                let opts = build_edit_options(
                    use_track,
                    &author,
                    if markup {
                        RichMode::Markup
                    } else {
                        RichMode::Plain
                    },
                    false,
                    true,
                    false,
                );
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
                let opts = build_edit_options(
                    use_track,
                    &author,
                    if markup {
                        RichMode::Markup
                    } else {
                        RichMode::Plain
                    },
                    false,
                    true,
                    false,
                );
                session
                    .apply_table_append_row(&pkg, table, &cells, &opts)
                    .map_err(|e| format!("op[{step_idx}] table_append_row: {e}"))?;
                details.push(format!("table_append_row t{table} ({} cells)", cells.len()));
            }
            BatchOp::Checkbox {
                label,
                checked,
                track,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                let opts =
                    build_edit_options(use_track, &author, RichMode::Plain, false, true, false);
                let rep = session
                    .apply_checkbox(&pkg, &label, checked, &opts)
                    .map_err(|e| format!("op[{step_idx}] checkbox: {e}"))?;
                details.push(format!("checkbox '{label}'={checked} (p{})", rep.para_idx));
            }
            BatchOp::AcceptAll {
                strip_comments,
                part,
            } => {
                let rep = session.with_synced_package(&mut pkg, step_idx, "accept_all", |pkg| {
                    crate::review_cmds::apply_review_accept_all_with_part(
                        pkg,
                        strip_comments,
                        part.as_deref(),
                    )
                    .map_err(|e| format!("op[{step_idx}] accept_all: {e}"))
                })?;
                details.push(format!(
                    "accept_all (ins={}, del={}, comments={})",
                    rep.ins_unwrapped, rep.del_removed, rep.comments_stripped
                ));
            }
            BatchOp::StripComments => {
                let c_cnt = session.with_synced_package(
                    &mut pkg,
                    step_idx,
                    "strip_comments",
                    strip_comments_from_package,
                )?;
                details.push(format!("strip_comments ({c_cnt} markers)"));
            }
            BatchOp::UnlinkCitations { kinds } => {
                let rep =
                    session.with_synced_package(&mut pkg, step_idx, "unlink_citations", |pkg| {
                        let scope = parse_unlink_scope(&kinds)?;
                        apply_cite_unlink(pkg, scope)
                            .map_err(|e| format!("op[{step_idx}] unlink_citations: {e}"))
                    })?;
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
                track,
                author: op_author,
            } => {
                let use_track = track.unwrap_or(default_track);
                let eff_author = op_author.as_deref().unwrap_or(&author);
                let track_opts = use_track.then(|| FormatTrackOptions::new(eff_author));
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
                        track_opts.as_ref(),
                    )
                    .map_err(|e| format!("op[{step_idx}] format_text: {e}"))?;
                if use_track && rep.items_updated > 0 {
                    track_used = true;
                }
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
                track,
                author: op_author,
            } => {
                let use_track = track.unwrap_or(default_track);
                let eff_author = op_author.as_deref().unwrap_or(&author);
                let track_opts = use_track.then(|| FormatTrackOptions::new(eff_author));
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
                        track_opts.as_ref(),
                    )
                    .map_err(|e| format!("op[{step_idx}] format_para: {e}"))?;
                if use_track && rep.items_updated > 0 {
                    track_used = true;
                }
                details.push(format!("format_para ({} paras)", rep.items_updated));
            }
            BatchOp::FormatPage {
                paper,
                orientation,
                margin,
                line_numbers,
                track,
                author: op_author,
            } => {
                let use_track = track.unwrap_or(default_track);
                let eff_author = op_author.as_deref().unwrap_or(&author);
                let track_opts = use_track.then(|| FormatTrackOptions::new(eff_author));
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
                let rep = session
                    .with_doc_xml_mutation(&pkg, |doc_xml| {
                        format_page_with_track(doc_xml, &spec, track_opts.as_ref())
                    })
                    .map_err(|e| format!("op[{step_idx}] format_page: {e}"))?;
                if use_track && rep.items_updated > 0 {
                    track_used = true;
                }
                details.push(format!("format_page ({} sections)", rep.items_updated));
            }
            BatchOp::FormatPreset {
                preset,
                track,
                author: op_author,
            } => {
                let use_track = track.unwrap_or(default_track);
                let eff_author = op_author.as_deref().unwrap_or(&author);
                let track_opts = use_track.then(|| FormatTrackOptions::new(eff_author));
                let p = FormatPreset::parse(&preset)
                    .map_err(|e| format!("op[{step_idx}] format_preset: {e}"))?;
                let rep = session
                    .with_doc_xml_mutation(&pkg, |doc_xml| {
                        format_preset_with_track(doc_xml, p, track_opts.as_ref())
                    })
                    .map_err(|e| format!("op[{step_idx}] format_preset: {e}"))?;
                if use_track && rep.items_updated > 0 {
                    track_used = true;
                }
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
                let rep =
                    session.with_synced_package(&mut pkg, step_idx, "cite_inject", |pkg| {
                        apply_cite_inject_with_specs(
                            pkg,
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
                        .map_err(|e| format!("op[{step_idx}] cite_inject: {e}"))
                    })?;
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
                let rep =
                    session.with_synced_package(&mut pkg, step_idx, "figure_replace", |pkg| {
                        apply_figure_replace(pkg, figure, &image, width_cm, height_cm)
                            .map_err(|e| format!("op[{step_idx}] figure_replace: {e}"))
                    })?;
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
                let rep =
                    session.with_synced_package(&mut pkg, step_idx, "figure_insert", |pkg| {
                        apply_figure_insert(
                            pkg,
                            &image,
                            para.as_deref(),
                            anchor.as_deref(),
                            width_cm,
                            height_cm,
                            caption.as_deref(),
                            descr.as_deref(),
                        )
                        .map_err(|e| format!("op[{step_idx}] figure_insert: {e}"))
                    })?;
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
                let rep =
                    session.with_synced_package(&mut pkg, step_idx, "figure_renumber", |pkg| {
                        apply_figure_renumber(pkg, &rule, use_track, &author)
                            .map_err(|e| format!("op[{step_idx}] figure_renumber: {e}"))
                    })?;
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
                let rep =
                    session.with_synced_package(&mut pkg, step_idx, "figure_sync", |pkg| {
                        apply_figure_sync(
                            pkg,
                            scope.as_deref().unwrap_or("main"),
                            numbering.as_deref(),
                            chapter.as_deref(),
                            label.as_deref(),
                            use_track,
                            &author,
                        )
                        .map_err(|e| format!("op[{step_idx}] figure_sync: {e}"))
                    })?;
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
                let rep =
                    session.with_synced_package(&mut pkg, step_idx, "figure_reorder", |pkg| {
                        apply_figure_reorder(
                            pkg,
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
                        .map_err(|e| format!("op[{step_idx}] figure_reorder: {e}"))
                    })?;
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
                let rep = session
                    .apply_comments_add(
                        &pkg,
                        para.as_deref(),
                        anchor.as_deref(),
                        target_text.as_deref(),
                        &text,
                        &author,
                        initials.as_deref(),
                        reply_to.as_deref(),
                    )
                    .map_err(|e| format!("op[{step_idx}] comments_add: {e}"))?;
                details.push(format!(
                    "comments_add #{} on p{}",
                    rep.comment_id, rep.para_idx
                ));
            }
            BatchOp::CommentsResolve { id, reopen } => {
                session
                    .sidecars
                    .sync_comment_sidecars_and_invalidate(&mut pkg);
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
                let rep = session.with_synced_package(&mut pkg, step_idx, "table_sync", |pkg| {
                    apply_table_sync(
                        pkg,
                        scope.as_deref().unwrap_or("main"),
                        numbering.as_deref(),
                        chapter.as_deref(),
                        label.as_deref(),
                        use_track,
                        &author,
                    )
                    .map_err(|e| format!("op[{step_idx}] table_sync: {e}"))
                })?;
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
                let rep =
                    session.with_synced_package(&mut pkg, step_idx, "table_reorder", |pkg| {
                        apply_table_reorder(
                            pkg,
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
                        .map_err(|e| format!("op[{step_idx}] table_reorder: {e}"))
                    })?;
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
                let rep = session.with_synced_package(&mut pkg, step_idx, "table_link", |pkg| {
                    apply_table_link(
                        pkg,
                        scope.as_deref().unwrap_or("main"),
                        numbering.as_deref(),
                        label.as_deref(),
                    )
                    .map_err(|e| format!("op[{step_idx}] table_link: {e}"))
                })?;
                details.push(format!(
                    "table_link (captions={}, refs={})",
                    rep.captions_linked, rep.prose_refs_linked
                ));
            }
            BatchOp::TableStyle {
                table,
                preset,
                track,
                author: op_author,
            } => {
                let use_track = track.unwrap_or(default_track);
                let eff_author = op_author.as_deref().unwrap_or(&author);
                let track_opts = use_track.then(|| FormatTrackOptions::new(eff_author));
                let rep = session
                    .apply_table_style(&pkg, table, &preset, track_opts.as_ref())
                    .map_err(|e| format!("op[{step_idx}] table_style: {e}"))?;
                if rep.track_changes {
                    track_used = true;
                }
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
                let rep =
                    session.with_synced_package(&mut pkg, step_idx, "table_insert_row", |pkg| {
                        apply_table_insert_row(
                            pkg, table, before_row, &cells, markup, use_track, &author,
                        )
                        .map_err(|e| format!("op[{step_idx}] table_insert_row: {e}"))
                    })?;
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
                session.with_synced_package(&mut pkg, step_idx, "table_delete_row", |pkg| {
                    crate::table_cmds::apply_table_delete_row_tracked(
                        pkg,
                        table,
                        row,
                        allow_citation_delete,
                        use_track,
                        &author,
                    )
                    .map_err(|e| format!("op[{step_idx}] table_delete_row: {e}"))
                })?;
                details.push(format!("table_delete_row t{table} row={row}"));
            }
            BatchOp::EqSync { numbering, track } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                let rep = session.with_synced_package(&mut pkg, step_idx, "eq_sync", |pkg| {
                    apply_eq_sync(pkg, numbering.as_deref(), use_track, &author)
                        .map_err(|e| format!("op[{step_idx}] eq_sync: {e}"))
                })?;
                details.push(format!(
                    "eq_sync ({} eqs, {} replacements)",
                    rep.equations_detected, rep.replacements
                ));
            }
            BatchOp::EqLink { numbering } => {
                let rep = session.with_synced_package(&mut pkg, step_idx, "eq_link", |pkg| {
                    apply_eq_link(pkg, numbering.as_deref())
                        .map_err(|e| format!("op[{step_idx}] eq_link: {e}"))
                })?;
                details.push(format!(
                    "eq_link (eqs={}, refs={})",
                    rep.equations_linked, rep.prose_refs_linked
                ));
            }
            BatchOp::ReviewAccept { ids, author } => {
                let rep =
                    session.with_synced_package(&mut pkg, step_idx, "review_accept", |pkg| {
                        apply_review_accept(pkg, ids, author)
                            .map_err(|e| format!("op[{step_idx}] review_accept: {e}"))
                    })?;
                details.push(format!(
                    "review_accept (ins={}, del={})",
                    rep.ins_unwrapped, rep.del_removed
                ));
            }
            BatchOp::ReviewReject { ids, author, all } => {
                let rep =
                    session.with_synced_package(&mut pkg, step_idx, "review_reject", |pkg| {
                        apply_review_reject(pkg, ids, author, all)
                            .map_err(|e| format!("op[{step_idx}] review_reject: {e}"))
                    })?;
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
                let rep = session
                    .apply_footnote_add(
                        &pkg,
                        para.as_deref(),
                        anchor.as_deref(),
                        after.as_deref(),
                        &text,
                        endnote,
                    )
                    .map_err(|e| format!("op[{step_idx}] footnote_add: {e}"))?;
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
                session.with_synced_package(&mut pkg, step_idx, "footnote_delete", |pkg| {
                    apply_footnote_delete_with_opts(pkg, id, endnote, allow_citation_delete)
                        .map_err(|e| format!("op[{step_idx}] footnote_delete: {e}"))
                })?;
                details.push(format!("footnote_delete #{id} (endnote={endnote})"));
            }
            BatchOp::LinkAdd {
                para,
                anchor,
                target_text,
                url,
            } => {
                let rep = session
                    .apply_link_add(&pkg, para.as_deref(), anchor.as_deref(), &target_text, &url)
                    .map_err(|e| format!("op[{step_idx}] link_add: {e}"))?;
                details.push(format!("link_add {} -> {}", rep.r_id, rep.url));
            }
            BatchOp::Sanitize {
                anonymize_authors,
                strip_rsids,
            } => {
                let rep = session.with_synced_package(&mut pkg, step_idx, "sanitize", |pkg| {
                    apply_sanitize(pkg, anonymize_authors.as_deref(), strip_rsids)
                        .map_err(|e| format!("op[{step_idx}] sanitize: {e}"))
                })?;
                details.push(format!(
                    "sanitize (authors={}, rsids={})",
                    rep.authors_anonymized, rep.rsids_removed
                ));
            }
            BatchOp::CiteBibInit { after, style } => {
                let rep =
                    session.with_synced_package(&mut pkg, step_idx, "cite_bib_init", |pkg| {
                        apply_cite_bib_init(pkg, after.as_deref(), style.as_deref())
                            .map_err(|e| format!("op[{step_idx}] cite_bib_init: {e}"))
                    })?;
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
                let rep = session.with_synced_package(&mut pkg, step_idx, "cite_edit", |pkg| {
                    apply_cite_edit_with_specs(
                        pkg,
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
                    .map_err(|e| format!("op[{step_idx}] cite_edit: {e}"))
                })?;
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
                let rep = session.with_synced_package(
                    &mut pkg,
                    step_idx,
                    "cite_sync_preview",
                    |pkg| {
                        apply_cite_sync_preview_with_opts(pkg, mode, with_bib)
                            .map_err(|e| format!("op[{step_idx}] cite_sync_preview: {e}"))
                    },
                )?;
                details.push(format!(
                    "cite_sync_preview ({} updated)",
                    rep.fields_updated
                ));
            }
            BatchOp::FormatPageBreak { after } => {
                session.with_synced_package(&mut pkg, step_idx, "format_page_break", |pkg| {
                    apply_format_page_break(pkg, &after)
                        .map_err(|e| format!("op[{step_idx}] format_page_break: {e}"))
                })?;
                details.push(format!("format_page_break after '{after}'"));
            }
            BatchOp::FormatLandscape { range } => {
                let (s, e) =
                    session.with_synced_package(&mut pkg, step_idx, "format_landscape", |pkg| {
                        apply_format_landscape(pkg, &range)
                            .map_err(|err| format!("op[{step_idx}] format_landscape: {err}"))
                    })?;
                details.push(format!("format_landscape p{s}..p{e}"));
            }
            BatchOp::FormatPageNum {
                section,
                format,
                restart,
                title_pg,
            } => {
                session.with_synced_package(&mut pkg, step_idx, "format_page_num", |pkg| {
                    apply_format_page_num(pkg, section, format.as_deref(), restart, title_pg)
                        .map_err(|e| format!("op[{step_idx}] format_page_num: {e}"))
                })?;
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
                let rep =
                    session.with_synced_package(&mut pkg, step_idx, "format_style_set", |pkg| {
                        apply_format_style_set(
                            pkg,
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
                        .map_err(|e| format!("op[{step_idx}] format_style_set: {e}"))
                    })?;
                details.push(format!(
                    "format_style_set '{}' ({} paras)",
                    rep.resolved_style_id, rep.paragraphs_updated
                ));
            }
            BatchOp::FormatClear { range } => {
                let cnt = session
                    .apply_format_clear(&pkg, &range)
                    .map_err(|e| format!("op[{step_idx}] format_clear: {e}"))?;
                details.push(format!("format_clear ({cnt} paras)"));
            }
            BatchOp::FormatToc { kind, after, title } => {
                let k = session.with_synced_package(&mut pkg, step_idx, "format_toc", |pkg| {
                    apply_format_toc(pkg, &kind, after.as_deref(), title.as_deref())
                        .map_err(|e| format!("op[{step_idx}] format_toc: {e}"))
                })?;
                details.push(format!("format_toc {k:?}"));
            }
            BatchOp::TableMerge {
                table,
                r1,
                c1,
                r2,
                c2,
            } => {
                session.with_synced_package(&mut pkg, step_idx, "table_merge", |pkg| {
                    apply_table_merge(pkg, table, r1, c1, r2, c2)
                        .map_err(|e| format!("op[{step_idx}] table_merge: {e}"))
                })?;
                details.push(format!("table_merge t{table} ({r1},{c1})..({r2},{c2})"));
            }
            BatchOp::TableSplit { table, row, col } => {
                session.with_synced_package(&mut pkg, step_idx, "table_split", |pkg| {
                    apply_table_split(pkg, table, row, col)
                        .map_err(|e| format!("op[{step_idx}] table_split: {e}"))
                })?;
                details.push(format!("table_split t{table} ({row},{col})"));
            }
            BatchOp::TableWidths {
                table,
                widths,
                percent,
            } => {
                session
                    .apply_table_widths(&pkg, table, &widths, percent)
                    .map_err(|e| format!("op[{step_idx}] table_widths: {e}"))?;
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
                track,
                author: op_author,
            } => {
                let use_track = track.unwrap_or(default_track);
                let eff_author = op_author.as_deref().unwrap_or(&author);
                let track_opts = use_track.then(|| FormatTrackOptions::new(eff_author));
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
                let rep = session
                    .apply_table_props(&pkg, table, &spec, track_opts.as_ref())
                    .map_err(|e| format!("op[{step_idx}] table_props: {e}"))?;
                if rep.track_changes {
                    track_used = true;
                }
                details.push(format!(
                    "table_props t{table} ({} updates)",
                    rep.replacements
                ));
            }
            BatchOp::ListAdd { kind, after, items } => {
                let parsed = crate::doc_cmds::parse_list_items_vec(&items)
                    .map_err(|e| format!("op[{step_idx}] list_add: {e}"))?;
                let (rep, _) =
                    session.with_synced_package(&mut pkg, step_idx, "list_add", |pkg| {
                        apply_list_add(pkg, &kind, after.as_deref(), &parsed)
                            .map_err(|e| format!("op[{step_idx}] list_add: {e}"))
                    })?;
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
                resource_dir,
                after,
                track,
            } => {
                let use_track = track.unwrap_or(default_track);
                track_used |= use_track;
                let rep = session.with_synced_package(&mut pkg, step_idx, "append_md", |pkg| {
                    apply_edit_append_md_ext_with_opts(
                        pkg,
                        md.as_deref(),
                        md_file.as_deref(),
                        resource_dir.as_deref(),
                        after.as_deref(),
                        use_track,
                        &author,
                        sandbox,
                    )
                    .map_err(|e| format!("op[{step_idx}] append_md: {e}"))
                })?;
                if rep.images_embedded > 0 || rep.images_skipped > 0 {
                    details.push(format!(
                        "append_md ({} paras, {} tables, {} images)",
                        rep.base.paragraphs_inserted, rep.base.tables_inserted, rep.images_embedded
                    ));
                } else {
                    details.push(format!(
                        "append_md ({} paras, {} tables)",
                        rep.base.paragraphs_inserted, rep.base.tables_inserted
                    ));
                }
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
                let rep = session.with_synced_package(
                    &mut pkg,
                    step_idx,
                    "header_footer_set",
                    |pkg| {
                        apply_header_footer_set(
                            pkg,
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
                        .map_err(|e| format!("op[{step_idx}] header_footer_set: {e}"))
                    },
                )?;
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

    fn save_test_docx_with_rels(path: &Path, body_xml: &str) {
        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            &format!(
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
                    r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
                    r#"<w:body>{body_xml}</w:body></w:document>"#
                ),
                body_xml = body_xml,
            ),
        );
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>"#,
                r#"</Relationships>"#,
            ),
        );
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
        pkg.save_atomic(
            path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();
    }

    fn run_ops_stepwise(src: &Path, out: &Path, ops: &[serde_json::Value]) {
        std::fs::copy(src, out).unwrap();
        for op_val in ops {
            let single_script: BatchScript = serde_json::from_value(serde_json::json!({
                "track_changes": false,
                "ops": [op_val]
            }))
            .unwrap();
            execute_batch_script(
                out,
                None,
                single_script,
                None,
                "Tester",
                None,
                CommitOptions::default(),
            )
            .unwrap();
        }
    }

    fn normalize_xml_timestamps(xml: &str) -> String {
        let re = regex::Regex::new(r#"(w:date|w16cex:dateUtc)="[^"]*""#).unwrap();
        re.replace_all(xml, r#"$1="NORM""#).into_owned()
    }

    #[test]
    fn batch_session_coalesces_expanded_workloads_into_single_parse_and_flush() {
        let _dir_guard =
            crate::config::TempDirGuard::create_unique("wordx_batch_coalesce_expanded_50");
        let dir = _dir_guard.path();
        let src = dir.join("fixture.docx");

        let mut body = String::new();
        for i in 0..100 {
            body.push_str(&format!(
                r#"<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Paragraph {i:03} alpha target</w:t></w:r></w:p>"#
            ));
        }
        for t in 0..4 {
            body.push_str(&format!(
                concat!(
                    r#"<w:tbl><w:tblPr><w:tblW w:w="8000" w:type="dxa"/></w:tblPr>"#,
                    r#"<w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid>"#,
                    r#"<w:tr><w:tc><w:p><w:r><w:t>T{t}H0</w:t></w:r></w:p></w:tc>"#,
                    r#"<w:tc><w:p><w:r><w:t>T{t}H1</w:t></w:r></w:p></w:tc></w:tr>"#,
                    r#"<w:tr><w:tc><w:p><w:r><w:t>T{t}R1C0</w:t></w:r></w:p></w:tc>"#,
                    r#"<w:tc><w:p><w:r><w:t>T{t}R1C1</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#
                ),
                t = t
            ));
        }
        save_test_docx_with_rels(&src, &body);

        // 1. 50 disjoint comments_add -> 1 parse, 1 flush, 1 pkg write.
        let comments_ops: Vec<serde_json::Value> = (0..50)
            .map(|i| {
                serde_json::json!({
                    "op": "comments_add",
                    "para": format!("p{}", i * 2),
                    "target_text": "alpha",
                    "text": format!("Review note {i}")
                })
            })
            .collect();
        let out_comments = dir.join("out_comments.docx");
        let (rep, stats) = execute_batch_script_with_stats(
            &src,
            Some(&out_comments),
            serde_json::from_value(serde_json::json!({"ops": comments_ops})).unwrap(),
            None,
            "Reviewer",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert_eq!(rep.ops_executed, 50);
        assert_eq!(stats.parse_count, 1, "50x comments_add parse_count");
        assert_eq!(stats.flush_count, 1, "50x comments_add flush_count");
        assert_eq!(stats.pkg_write_count, 1, "50x comments_add pkg_write_count");
        let c_pkg = DocxPackage::open(&out_comments).unwrap();
        let c_xml = c_pkg.read_part_string("word/comments.xml").unwrap();
        assert_eq!(c_xml.matches("<w:comment ").count(), 50);

        // 2. 25 replace_text interleaved with 25 comments_add on disjoint paragraphs.
        let mut mixed_rc_ops = Vec::with_capacity(50);
        for i in 0..25 {
            mixed_rc_ops.push(serde_json::json!({
                "op": "replace_text",
                "para": format!("p{}", i * 2),
                "old": "alpha",
                "new": "beta"
            }));
            mixed_rc_ops.push(serde_json::json!({
                "op": "comments_add",
                "para": format!("p{}", i * 2 + 1),
                "text": format!("Comment {i}")
            }));
        }
        let out_rc = dir.join("out_rc.docx");
        let (rep, stats) = execute_batch_script_with_stats(
            &src,
            Some(&out_rc),
            serde_json::from_value(serde_json::json!({"ops": mixed_rc_ops})).unwrap(),
            None,
            "Reviewer",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert_eq!(rep.ops_executed, 50);
        assert_eq!(
            stats.parse_count, 1,
            "25x replace + 25x comments parse_count"
        );
        assert_eq!(
            stats.flush_count, 1,
            "25x replace + 25x comments flush_count"
        );
        assert_eq!(
            stats.pkg_write_count, 1,
            "25x replace + 25x comments pkg_write_count"
        );

        // 3. 50 disjoint untracked delete_para (descending indices to keep logical targets clear).
        let delete_ops: Vec<serde_json::Value> = (0..50)
            .rev()
            .map(|i| {
                serde_json::json!({
                    "op": "delete_para",
                    "para": format!("p{}", i * 2)
                })
            })
            .collect();
        let out_del = dir.join("out_del.docx");
        let (rep, stats) = execute_batch_script_with_stats(
            &src,
            Some(&out_del),
            serde_json::from_value(serde_json::json!({"ops": delete_ops})).unwrap(),
            None,
            "Reviewer",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert_eq!(rep.ops_executed, 50);
        assert_eq!(stats.parse_count, 1, "50x delete_para parse_count");
        assert_eq!(stats.flush_count, 1, "50x delete_para flush_count");
        assert_eq!(stats.pkg_write_count, 1, "50x delete_para pkg_write_count");
        let del_doc = DocxPackage::open(&out_del)
            .unwrap()
            .read_part_string("word/document.xml")
            .unwrap();
        let del_idx = DocumentIndex::parse(&del_doc).unwrap();
        assert_eq!(del_idx.paragraphs.len(), 50 + 16);

        // 4. 50 disjoint insert_after (descending indices).
        let insert_ops: Vec<serde_json::Value> = (0..50)
            .rev()
            .map(|i| {
                serde_json::json!({
                    "op": "insert_after",
                    "para": format!("p{}", i * 2),
                    "text": format!("Inserted {i}")
                })
            })
            .collect();
        let out_ins = dir.join("out_ins.docx");
        let (rep, stats) = execute_batch_script_with_stats(
            &src,
            Some(&out_ins),
            serde_json::from_value(serde_json::json!({"ops": insert_ops})).unwrap(),
            None,
            "Reviewer",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert_eq!(rep.ops_executed, 50);
        assert_eq!(stats.parse_count, 1, "50x insert_after parse_count");
        assert_eq!(stats.flush_count, 1, "50x insert_after flush_count");
        assert_eq!(stats.pkg_write_count, 1, "50x insert_after pkg_write_count");
        let ins_doc = DocxPackage::open(&out_ins)
            .unwrap()
            .read_part_string("word/document.xml")
            .unwrap();
        let ins_idx = DocumentIndex::parse(&ins_doc).unwrap();
        assert_eq!(ins_idx.paragraphs.len(), 150 + 16);

        // 5. Mixed link_add + footnote_add (footnote & endnote) + format_clear + table_style
        //    + table_widths + table_props + table_append_row on disjoint targets.
        let mixed_all_ops = serde_json::json!([
            {"op": "link_add", "para": "p0", "target_text": "alpha", "url": "https://example.org/a"},
            {"op": "link_add", "para": "p1", "target_text": "alpha", "url": "https://example.org/b"},
            {"op": "footnote_add", "para": "p2", "after": "alpha", "text": "Footnote one"},
            {"op": "footnote_add", "para": "p3", "after": "alpha", "text": "Endnote one", "endnote": true},
            {"op": "format_clear", "range": "p4-p6"},
            {"op": "table_style", "table": 0, "preset": "three-line"},
            {"op": "table_widths", "table": 1, "widths": [3000, 5000]},
            {"op": "table_props", "table": 2, "h_align": "center", "shading": "E8EEF5"},
            {"op": "table_append_row", "table": 3, "cells": ["New0", "New1"]}
        ]);
        let out_mixed = dir.join("out_mixed.docx");
        let (rep, stats) = execute_batch_script_with_stats(
            &src,
            Some(&out_mixed),
            serde_json::from_value(serde_json::json!({"ops": mixed_all_ops})).unwrap(),
            None,
            "Reviewer",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert_eq!(rep.ops_executed, 9);
        assert_eq!(stats.parse_count, 1, "mixed expanded ops parse_count");
        assert_eq!(stats.flush_count, 1, "mixed expanded ops flush_count");
        assert_eq!(
            stats.pkg_write_count, 1,
            "mixed expanded ops pkg_write_count"
        );
    }

    #[test]
    fn batch_session_expanded_ops_match_stepwise_execution() {
        let _dir_guard =
            crate::config::TempDirGuard::create_unique("wordx_batch_expanded_diff_equiv");
        let dir = _dir_guard.path();
        let src = dir.join("source.docx");
        let out_coalesced = dir.join("coalesced.docx");
        let out_stepwise = dir.join("stepwise.docx");

        let body = concat!(
            r#"<w:p><w:r><w:t>P0 alpha anchor</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>P1 beta link target</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>P2 gamma note target</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>P3 delta endnote target</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:b/><w:i/></w:rPr><w:t>P4 formatted clear me</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>P5 tracked delete me</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>P6 untracked delete me</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>P7 insert before anchor</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>P8 comment anchor</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tblPr><w:tblW w:w="8000" w:type="dxa"/></w:tblPr>"#,
            r#"<w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>H0</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>H1</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>R1C0</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>R1C1</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:tbl><w:tblPr><w:tblW w:w="8000" w:type="dxa"/></w:tblPr>"#,
            r#"<w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>T1H0</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>T1H1</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        );
        save_test_docx_with_rels(&src, body);

        let ops_json = serde_json::json!([
            {"op": "comments_add", "para": "p0", "target_text": "alpha", "text": "Root comment"},
            {"op": "comments_add", "para": "p8", "text": "Reply comment", "reply_to": "1"},
            {"op": "link_add", "para": "p1", "target_text": "link target", "url": "https://example.org/one"},
            {"op": "footnote_add", "para": "p2", "after": "gamma", "text": "Footnote body"},
            {"op": "footnote_add", "para": "p3", "after": "delta", "text": "Endnote body", "endnote": true},
            {"op": "format_clear", "range": "p4-p4"},
            {"op": "delete_para", "para": "p5", "track": true},
            {"op": "delete_para", "para": "p6"},
            {"op": "insert_before", "para": "p6", "text": "Inserted before P7"},
            {"op": "insert_after", "para": "p0", "text": "Inserted after P0"},
            {"op": "table_style", "table": 0, "preset": "three-line"},
            {"op": "table_widths", "table": 1, "widths": [3500, 4500]},
            {"op": "table_props", "table": 1, "h_align": "center", "shading": "E8EEF5"},
            {"op": "table_append_row", "table": 0, "cells": ["R2C0", "R2C1"]},
            {"op": "replace_text", "anchor": "Inserted before P7", "old": "before", "new": "right before"}
        ]);
        let ops_arr = ops_json.as_array().unwrap();

        let coalesced_script: BatchScript = serde_json::from_value(serde_json::json!({
            "track_changes": false,
            "ops": ops_json
        }))
        .unwrap();
        let (summary, _stats) = execute_batch_script_with_stats(
            &src,
            Some(&out_coalesced),
            coalesced_script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert_eq!(summary.ops_executed, ops_arr.len());

        run_ops_stepwise(&src, &out_stepwise, ops_arr);

        let pkg_c = DocxPackage::open(&out_coalesced).unwrap();
        let pkg_s = DocxPackage::open(&out_stepwise).unwrap();
        for part in [
            "word/document.xml",
            "word/comments.xml",
            "word/commentsExtended.xml",
            "word/commentsIds.xml",
            "word/footnotes.xml",
            "word/endnotes.xml",
            "word/_rels/document.xml.rels",
            "[Content_Types].xml",
        ] {
            let xml_c = pkg_c.read_part_string(part).unwrap();
            let xml_s = pkg_s.read_part_string(part).unwrap();
            assert_eq!(
                normalize_xml_timestamps(&xml_c),
                normalize_xml_timestamps(&xml_s),
                "part {part} must be byte-identical between coalesced and stepwise execution"
            );
        }
    }

    #[test]
    fn batch_session_conflict_flushes_match_stepwise_execution() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_batch_conflict_flushes");
        let dir = _dir_guard.path();
        let src = dir.join("source.docx");
        let out_coalesced = dir.join("coalesced.docx");
        let out_stepwise = dir.join("stepwise.docx");

        let body = concat!(
            r#"<w:p><w:r><w:t>First paragraph</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Second paragraph</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Third paragraph</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc>"#,
            r#"<w:p><w:r><w:t>Cell para 1</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Cell para 2</w:t></w:r></w:p>"#,
            r#"</w:tc></w:tr></w:tbl>"#,
        );
        save_test_docx_with_rels(&src, body);

        // Exercises:
        // - editing a newly inserted paragraph (PendingInserted flush)
        // - adding two comments to the same paragraph (dirty para conflict flush)
        // - inserting twice at the same anchor (duplicate zero-length insert offset flush)
        // - colliding boundary: insert_after p3 + insert_before p4 (same byte offset flush)
        // - comments_add followed by comments_resolve (comment sidecar flush)
        // - deleting one of two paragraphs in a table cell
        let ops_json = serde_json::json!([
            {"op": "insert_after", "para": "p0", "text": "Fresh para"},
            {"op": "replace_text", "para": "p1", "old": "Fresh", "new": "Edited"},
            {"op": "comments_add", "para": "p0", "text": "First comment on p0"},
            {"op": "comments_add", "para": "p0", "text": "Second comment on p0"},
            {"op": "comments_resolve", "id": "1"},
            {"op": "insert_after", "para": "p2", "text": "After p2 A"},
            {"op": "insert_after", "para": "p2", "text": "After p2 B"},
            {"op": "insert_after", "para": "p4", "text": "Boundary A"},
            {"op": "insert_before", "para": "p6", "text": "Boundary B"},
            {"op": "delete_para", "anchor": "Cell para 2"}
        ]);
        let ops_arr = ops_json.as_array().unwrap();

        let coalesced_script: BatchScript = serde_json::from_value(serde_json::json!({
            "track_changes": false,
            "ops": ops_json
        }))
        .unwrap();
        let (summary, _stats) = execute_batch_script_with_stats(
            &src,
            Some(&out_coalesced),
            coalesced_script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert_eq!(summary.ops_executed, ops_arr.len());

        run_ops_stepwise(&src, &out_stepwise, ops_arr);

        let pkg_c = DocxPackage::open(&out_coalesced).unwrap();
        let pkg_s = DocxPackage::open(&out_stepwise).unwrap();
        for part in [
            "word/document.xml",
            "word/comments.xml",
            "word/commentsExtended.xml",
            "word/commentsIds.xml",
        ] {
            let xml_c = pkg_c.read_part_string(part).unwrap();
            let xml_s = pkg_s.read_part_string(part).unwrap();
            assert_eq!(
                normalize_xml_timestamps(&xml_c),
                normalize_xml_timestamps(&xml_s),
                "conflict-flush part {part} must match stepwise execution"
            );
        }

        // Deleting both paragraphs in the same table cell in one batch must flush and
        // enforce sole-cell-paragraph protection on the second delete.
        let sole_cell_script: BatchScript = serde_json::from_value(serde_json::json!({
            "ops": [
                {"op": "delete_para", "para": "p3"},
                {"op": "delete_para", "para": "p3"}
            ]
        }))
        .unwrap();
        let err = execute_batch_script(
            &src,
            Some(&dir.join("sole_cell_fail.docx")),
            sole_cell_script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap_err();
        assert!(
            err.to_ascii_lowercase().contains("cell")
                || err.to_ascii_lowercase().contains("sole")
                || err.to_ascii_lowercase().contains("last"),
            "expected sole-cell-paragraph rejection, got: {err}"
        );
    }

    #[test]
    fn batch_consecutive_checkbox_ops_flush_updated_text_and_match_stepwise() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_batch_checkbox_dirty");
        let dir = _dir_guard.path();
        let src = dir.join("source.docx");
        let out_coalesced = dir.join("coalesced.docx");
        let out_stepwise = dir.join("stepwise.docx");

        let body = concat!(
            r#"<w:p><w:r><w:t>□ Task 1</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>□ Task 2</w:t></w:r></w:p>"#,
        );
        save_test_docx_with_rels(&src, body);

        // Non-conflict path:
        // - op[0] toggles Task 1 (□ -> ☑) and sets has_dirty_text_edits
        // - op[1] anchor-matches the newly produced "☑ Task 1" text
        // - op[2] toggles Done 1 back (☑ -> □)
        // - op[3] toggles Task 2 (□ -> ☑)
        // - op[4] toggles Task 2 back (☑ -> □), proving op[3] flushed updated text
        // Conflict-refetch path:
        // - op[5] format_text marks p1 dirty without setting has_dirty_text_edits
        // - op[6] toggles Task 2 (□ -> ☑) via the para_conflicts refetch branch
        // - op[7] toggles Task 2 back (☑ -> □), proving conflict branch set has_dirty_text_edits
        let ops_json = serde_json::json!([
            { "op": "checkbox", "label": "Task 1", "checked": true },
            { "op": "replace_text", "anchor": "☑ Task 1", "old": "Task 1", "new": "Done 1" },
            { "op": "checkbox", "label": "Done 1", "checked": false },
            { "op": "checkbox", "label": "Task 2", "checked": true },
            { "op": "checkbox", "label": "Task 2", "checked": false },
            { "op": "format_text", "para": "p1", "bold": true },
            { "op": "checkbox", "label": "Task 2", "checked": true },
            { "op": "checkbox", "label": "Task 2", "checked": false }
        ]);
        let ops_arr = ops_json.as_array().unwrap();
        let script: BatchScript = serde_json::from_value(serde_json::json!({
            "track_changes": false,
            "ops": ops_json
        }))
        .unwrap();

        let (summary, _stats) = execute_batch_script_with_stats(
            &src,
            Some(&out_coalesced),
            script,
            None,
            "Tester",
            None,
            CommitOptions::default(),
        )
        .unwrap();
        assert_eq!(summary.ops_executed, ops_arr.len());

        run_ops_stepwise(&src, &out_stepwise, ops_arr);

        let pkg_c = DocxPackage::open(&out_coalesced).unwrap();
        let pkg_s = DocxPackage::open(&out_stepwise).unwrap();
        let xml_c = pkg_c.read_part_string("word/document.xml").unwrap();
        let xml_s = pkg_s.read_part_string("word/document.xml").unwrap();
        assert_eq!(
            normalize_xml_timestamps(&xml_c),
            normalize_xml_timestamps(&xml_s)
        );
        assert!(xml_c.contains("□ Done 1"));
        assert!(xml_c.contains("□ Task 2"));
    }
}
