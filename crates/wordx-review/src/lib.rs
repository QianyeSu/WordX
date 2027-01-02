pub mod accept;
pub mod bookmarks;
pub mod chart;
pub mod comments;
pub mod diff;
pub mod edit;
pub mod edit_split;
pub mod figure;
pub mod footnotes;
pub mod format;
pub mod hyperlinks;
pub mod layout;
pub mod lint;
pub mod markdown;
pub mod merge;
pub mod merge_feedback;
pub mod meta;
pub mod numbering;
pub(crate) mod ooxml_props;
pub mod rich;
pub mod sanitize;
pub mod scope;
pub mod sdt;
pub mod split;
pub mod stats;
pub mod styles;
pub mod table_edit;
pub mod template;
pub mod textbox;
pub mod time_util;
pub mod track;
pub mod validate_scan;
pub mod xref;

use thiserror::Error;

pub use accept::{
    AcceptHazard, AcceptReport, AuthorRevisionSummary, ExportCleanOptions, ExportCleanReport,
    REVIEW_MARKUP_HEX_COLORS, RejectReport, RevisionEntry, RevisionFilter, RevisionHotspot,
    RevisionSummaryReport, accept_all_revisions, accept_revisions,
    format_revision_summary_markdown, list_revisions, reject_revisions,
    scan_and_clean_review_colors, strip_comment_entries_from_content_types,
    strip_comment_entries_from_rels, strip_comments_from_document_xml,
};
pub use bookmarks::{
    AddBookmarkResult, BookmarkInfo, BookmarkIssue, DeleteBookmarkResult, add_bookmark,
    delete_bookmark, list_bookmarks,
};
pub use chart::{
    ChartAxisInfo, ChartInfo, ChartSeriesInfo, ChartSummary, ChartUpdateReport, ChartUpdateSpec,
    NestedXlsxPackage, XlsxCellUpdate, XlsxCellValue, inspect_chart, list_charts, parse_chart_xml,
    parse_csv_f64_values, parse_csv_strings, update_chart_data, update_xlsx_worksheet_cells,
};
pub use comments::{
    AddCommentPatchResult, AddCommentResult, CommentAllocState, CommentExportFormat,
    CommentExportOptions, CommentExportReport, CommentItem, CommentReplyItem, CommentThread,
    DeleteCommentResult, add_comment_into_patches, ensure_comments_in_content_types,
    ensure_comments_in_rels, export_comments_threads, parse_comment_export_format, parse_comments,
    parse_comments_full, resolve_comment,
};
pub use diff::{DiffReport, diff_documents};
pub use edit::{
    EditOptions, EditReport, ParaSelector, edit_delete_paragraph,
    edit_delete_paragraph_into_patches, edit_insert_paragraph, edit_insert_paragraph_into_patches,
    edit_replace_text, edit_replace_text_into_patches, edit_replace_text_with_opts,
    resolve_paragraph,
};
pub use edit_split::{SplitParaOptions, SplitParaReport, edit_split_paragraph};
pub use figure::{
    ExtentSpan, FigureAuditEntry, FigureAuditExtendedOptions, FigureAuditIssue, FigureAuditOptions,
    FigureAuditReport, FigureCaptionOptions, FigureEntry, FigureHAlign, FigureInsertOptions,
    FigureOverflowFixItem, FigureOverflowFixReport, FigurePropsReport, FigurePropsUpdate,
    FigureSelector, FigureSourceStatus, FigureWrapMode, ImageDimensionsMeta, ImageFormat,
    ImageInfo, RenumberChange, RenumberReport, RenumberRule, SourceMediaCandidate,
    append_image_relationship, audit_figures_with_opts, build_drawing_xml,
    build_svg_drawing_xml_with_wrap, compute_target_emu_with_max_width, deduplicate_drawing_name,
    ensure_image_content_type, ensure_svg_content_type, fix_figure_margin_overflows,
    insert_figure_paragraph_with_opts, inspect_image_dimensions, list_figures, next_doc_pr_id,
    next_doc_pr_id_across_parts, next_drawing_ids_across_parts, next_media_paths,
    patch_drawing_dimensions, patch_figure_properties, read_image_info, renumber_figures,
    replace_figure_media_in_drawing, resolve_part_image_rels, section_textwidth_emu,
};
pub use footnotes::{
    AddNotePatchResult, AddNoteResult, ConvertNotesResult, ConvertedNoteMapping, NoteItem,
    NoteKind, add_note, add_note_into_patches, convert_note, delete_note_with_opts,
    ensure_notes_in_content_types, ensure_notes_in_rels, list_notes, max_note_id,
};
pub use format::{
    AlignKind, CleanOutlineReport, CleanUnusedFontsReport, CleanedOutlinePara, DocGridKind,
    EmbeddedFontRef, FontTableAuditReport, FontTableEntry, FormatInspectReport, FormatPreset,
    FormatReport, IndentSpec, LineNumberMode, LineNumberStyleSpec, LineSpacingSpec,
    OrientationKind, PageLayoutSpec, PaperKind, ParaFormatSpec, ParaScope, ReplaceFontReport,
    TextFormatSpec, audit_font_table, clean_stray_outline_levels, clean_unused_fonts_in_font_table,
    format_math, format_math_in_scope, format_page, format_page_with_track, format_para,
    format_para_into_patches, format_para_with_clear_tabs,
    format_para_with_clear_tabs_into_patches, format_para_with_clear_tabs_into_patches_with_track,
    format_para_with_clear_tabs_tracked, format_preset, format_preset_with_track, format_text,
    format_text_into_patches, format_text_into_patches_with_track, format_text_with_track,
    inspect_formatting, is_safe_standard_font, normalize_color, parse_font_size_pt,
    parse_length_twips, parse_pt_value, replace_font_in_font_table, replace_font_in_xml,
    resolve_scope,
};
pub use hyperlinks::{
    AddHyperlinkPatchResult, AddHyperlinkResult, BrokenHyperlink, HyperlinkItem,
    UpdateHyperlinkOptions, UpdateHyperlinkResult, add_hyperlink, add_hyperlink_into_patches,
    find_non_hyperlink_rel_error, list_hyperlinks, max_rel_id_in_rels, update_hyperlink,
    validate_hyperlinks, validate_hyperlinks_from_scan,
};
pub use layout::{
    HeaderFooterKind, HeaderFooterListReport, HeaderFooterRefInfo, HeaderFooterSlot,
    NoteNumberFormat, NotePropsSpec, NoteRestart, PageBorderResult, PageBorderSpec,
    PageBorderStyle, PageNumberContinuityIssue, PageNumberFormat, SectionBreakKind,
    SectionContinuityInfo, SectionHeaderFooterInfo, SectionInfo, SectionMargins,
    SetHeaderFooterResult, SetHeaderFooterSpec, SetNotePropsResult, UnlinkHeaderFooterResult,
    WatermarkResult, WatermarkSpec, apply_watermark, audit_section_page_numbering,
    insert_page_break, insert_section_break, inspect_section_continuity, list_headers_footers,
    list_sections, set_header_footer, set_note_props, set_page_border, set_section_page_numbers,
    unlink_header_footer, update_section_layout, update_section_layout_with_track,
    wrap_range_as_landscape_section,
};
pub use lint::{
    FontAuditReport, FontUsage, LintIssue, LintProfile, LintSeverity, LintXmlScan, StylesLintCache,
    audit_document_fonts, detect_mojibake_font, lint_document, lint_document_with_scan,
    lint_document_with_styles, lint_font_table_parts, lint_font_table_parts_with_scan,
    lint_mojibake_font_table_xml, lint_mojibake_rfonts_in_xml, lint_submission_package_parts,
    lint_word_windows_refusal_from_scans, lint_word_windows_refusal_parts_with_scan,
};
pub use markdown::{
    AppendMarkdownExtOptions, AppendMarkdownExtReport, AppendMarkdownOptions, AppendMarkdownReport,
    DEFAULT_MAX_MD_IMAGE_BYTES, DEFAULT_MAX_MD_TOTAL_MEDIA_BYTES, ExportMarkdownExtOptions,
    ExportMarkdownOptions, ExportMarkdownResult, MarkdownImageLimits, MarkdownImageResolution,
    MarkdownView, ParsedFrontmatter, ResolvedMarkdownImage, append_markdown_to_pkg_ext,
    append_markdown_to_pkg_ext_with_image_resolver, export_markdown_with_ext_opts,
    parse_yaml_frontmatter,
};
pub use merge::{
    MergeBreakKind, MergeOptions, MergePackageRead, MergePackageWrite, MergeReport,
    MergedPartSummary, merge_packages,
};
pub use merge_feedback::{
    MergeConflictItem, MergeFeedbackOptions, MergeFeedbackReport, merge_coauthor_feedback,
};
pub use meta::{
    MetaGetReport, MetaSetResult, MetaSetSpec, apply_meta_set, inspect_full_metadata,
    parse_custom_properties,
};
pub use numbering::{
    AddListOptions, AddListResult, ListItemInput, ListKind, NumberedParaInfo, RestartListResult,
    add_list_items, add_list_items_with_opts, ensure_numbering_in_content_types,
    ensure_numbering_in_rels, list_numbered_paragraphs, restart_list_range,
};
pub use rich::{
    MathEditReport, MathEntry, MathSelector, RichMode, compile_inline_xml, delete_math_span,
    list_math_spans, replace_math_span,
};
pub use sanitize::{
    DocPrDuplicate, DocPrFixReport, MediaAuditReport, MetadataReport, SanitizeReport,
    SecurityAuditReport, SecurityFinding, SecurityRelStripResult, SecurityThreatKind,
    anonymize_authors_in_xml, audit_media_references, audit_media_references_from_scans,
    audit_package_security, audit_package_security_from_scans, classify_dangerous_rel_uri,
    classify_dangerous_rel_uri_for_mode, collect_part_rel_ids, find_duplicate_docpr_ids,
    find_duplicate_docpr_ids_from_scans, fix_duplicate_docpr_ids_in_parts, inspect_metadata,
    is_macro_or_activex_part, is_ole_embedding_part, normalize_macro_enabled_content_types,
    prune_content_type_overrides_for_parts, prune_unused_media_rels_in_xml, resolve_rel_target,
    sanitize_app_xml, sanitize_core_xml, source_part_for_rels, strip_external_template_in_settings,
    strip_hidden_text_in_xml, strip_rsids_in_xml, strip_security_refs_in_xml,
    strip_security_rels_in_xml,
};
pub use scope::ScopeQuery;
pub use sdt::{SdtDetail, SdtInfo, SdtKind, SdtSelector, SdtSetReport, sdt_get, sdt_list, sdt_set};
pub use split::{
    ParaRangeSpec, SplitByKind, SplitOptions, SplitPackageWrite, SplitReport, SplitSliceInfo,
    SplitSliceOutput, parse_para_ranges, split_package,
};
pub use stats::{
    DocStatsReport, FilteredStatsReport, ResolvedSectionSpan, SectionStats, StatsFilterOptions,
    StatsOptions, StatsView, compute_document_stats, compute_document_stats_filtered,
    extract_inline_outline_lvl, infer_heading_level_from_name, is_cjk_ideograph,
    parse_styles_heading_levels, resolve_document_section_spans, resolve_section_para_range,
    sync_app_xml_stats,
};
pub use styles::{
    BibParaHardeningOptions, BibParaHardeningReport, HardenBibliographyStyleOptions,
    HardenBibliographyStyleReport, HardenTocStylesOptions, HardenTocStylesReport, StyleDef,
    StyleImportOptions, StyleImportReport, StyleSpec, TocInsertOptions, TocInsertReport, TocKind,
    apply_paragraph_style, clear_direct_formatting, clear_direct_formatting_for_indices,
    clear_direct_formatting_into_patches, clear_direct_formatting_paras_into_patches,
    create_or_update_style, default_minimal_styles_xml, ensure_styles_in_content_types,
    ensure_styles_in_rels, ensure_theme_in_content_types, ensure_theme_in_rels,
    harden_bibliography_paragraphs, harden_bibliography_paragraphs_with_opts,
    harden_bibliography_styles, harden_toc_styles, import_styles_xml,
    insert_or_refresh_toc_field_with_opts, insert_toc_field, insert_toc_field_with_opts,
    list_styles, parse_toc_level_range, resolve_style_id, sync_line_number_character_style,
};
pub use table_edit::{
    CellMarginsSpec, CellVAlign, TableExportFormat, TableExportReport, TableFormulaReport,
    TableFromCsvOptions, TableFromCsvReport, TableHAlign, TablePreset, TablePropsSpec,
    parse_delimited_csv, table_append_row, table_append_row_into_patches, table_convert_to_text,
    table_delete_row, table_delete_row_tracked, table_delete_row_with_opts, table_export,
    table_from_csv, table_insert_row, table_merge_cells, table_set_cell,
    table_set_cell_into_patches, table_set_col_widths,
    table_set_col_widths_in_section_into_patches, table_set_col_widths_into_patches,
    table_set_formula, table_set_props, table_set_props_into_patches,
    table_set_props_into_patches_with_track, table_set_props_with_track, table_split_cell,
    table_style_preset, table_style_preset_into_patches,
    table_style_preset_into_patches_with_track, table_style_preset_with_track,
    table_style_three_line, table_style_three_line_with_opts, toggle_checkbox,
    toggle_checkbox_into_patches,
};
pub use template::{
    TemplateFillOptions, TemplateFillReport, TemplateInspectReport, TemplateOccurrence,
    TemplateValue, TemplateVarInfo, TemplateVarKind, TemplateWarning, fill_templates_in_parts,
    inspect_templates_in_parts, inspect_templates_in_parts_with_opts,
};
pub use textbox::{
    TextboxDetail, TextboxInfo, TextboxReplaceReport, TextboxSelector, list_textboxes,
    read_textbox, replace_textbox_text, resolve_textbox,
};
pub use track::{FormatTrackOptions, PropChangeKind, TrackChangeBuilder};
pub use validate_scan::{PartValidationScan, ScannedHyperlink, ScannedImageRelRef};
pub use wordx_omml::{MathFormatOptions, MathFormatReport};
pub use xref::{
    CrossDocRenumberOptions, CrossDocRenumberReport, DanglingRef, EquationBlock, EquationKind,
    EquationSyncReport, FigureBlock, FigureReorderReport, FigureScope, FigureSyncReport,
    FrontMatterDiffItem, FrontMatterParagraph, FrontMatterRole, FrontMatterSnapshot,
    FrontMatterSyncOptions, FrontMatterSyncReport, LabelKey, LinkEquationXrefReport,
    LinkTableXrefReport, LinkXrefReport, NumberedEqLayout, NumberedEqOptions, NumberedEqReport,
    NumberingMode, OrphanCaption, RenumberEdit, TableBlock, TableReorderReport, TableScope,
    TableSyncReport, TocSyncOptions, TocSyncReport, XrefEntry, XrefOptions, XrefSyncReport,
    detect_equation_blocks_with_opts, detect_figure_blocks_with_opts,
    detect_table_blocks_with_opts, extract_front_matter, find_orphan_captions,
    insert_numbered_equation, link_equation_xrefs_with_opts, link_figure_xrefs_with_opts,
    link_table_xrefs_with_opts, list_xrefs, renumber_cross_doc_mentions, reorder_figures_by_label,
    reorder_tables_by_label, sync_equations_auto_with_opts, sync_figures_auto_with_opts,
    sync_front_matter_paragraphs, sync_native_xrefs, sync_tables_auto_with_opts, sync_toc_fields,
    sync_toc_fields_with_opts,
};

#[derive(Debug, Error)]
pub enum ReviewError {
    #[error("XML parse error: {0}")]
    Xml(String),
    #[error("span patch error: {0}")]
    Span(#[from] wordx_span::SpanError),
    #[error("cannot wrap <m:oMath> directly inside <w:ins> or <w:del>")]
    IllegalMathInRevision,
    #[error("{0}")]
    Edit(String),
}

#[inline]
pub(crate) fn trim_ascii_bytes(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = bytes.split_last() {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

#[inline]
pub(crate) fn is_bytes_disabled_on_off(bytes: &[u8]) -> bool {
    let t = trim_ascii_bytes(bytes);
    t == b"0" || t.eq_ignore_ascii_case(b"false") || t.eq_ignore_ascii_case(b"off")
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordx_cite::validate_citations;
    use wordx_span::DocumentIndex;

    #[test]
    fn parses_comments_xml() {
        let xml = r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:comment w:id="42" w:author="Reviewer" w:date="2026-10-01T00:00:00Z" w:initials="R"><w:p><w:r><w:t>Please clarify.</w:t></w:r></w:p></w:comment></w:comments>"#;
        let items = parse_comments(xml).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "42");
        assert_eq!(items[0].text, "Please clarify.");
    }

    #[test]
    fn track_builder_rejects_omath_wrapping() {
        let mut tb = TrackChangeBuilder::new("Author", "2026-11-30T00:00:00Z", 10);
        let ok = tb.wrap_insertion("<w:r><w:t>hi</w:t></w:r>").unwrap();
        assert!(ok.contains(r#"w:id="11""#));
        assert!(tb.wrap_insertion("<m:oMath/>").is_err());
    }

    #[test]
    fn linter_flags_spacing_emdash_hyphen_uppercase_p_and_slash_math() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:t> leading</w:t></w:r><w:r><w:t xml:space="preserve"> during 2020-2025 — slope -1.2 (P &lt; 0.01).</w:t></w:r><m:oMath><m:r><m:t>a/b</m:t></m:r></m:oMath></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let issues = lint_document(doc, &idx, LintProfile::Nature);
        let codes: Vec<&str> = issues.iter().map(|i| i.code.as_str()).collect();
        assert!(codes.contains(&"W001"));
        assert!(codes.contains(&"W003"));
        assert!(codes.contains(&"W004"));
        assert!(codes.contains(&"W005"));
        assert!(codes.contains(&"W006"));
    }

    #[test]
    fn cross_run_tracked_replace_keeps_omath_outside_ins_and_preserves_zotero() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p>"#,
            r#"<w:pPr><w:pStyle w:val="Normal"/></w:pPr>"#,
            r#"<w:r><w:t xml:space="preserve">The old </w:t></w:r><w:r><w:t>flux value</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1","citationItems":[{"id":1}]} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let opts = EditOptions {
            track_changes: true,
            author: "Reviewer".to_string(),
            date_iso: Some("2026-11-30T00:00:00Z".to_string()),
            mode: RichMode::Markup,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (updated, rep) = edit_replace_text(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "old flux",
            "rate $x_i$ (*p* < 0.01)",
            false,
            &opts,
        )
        .unwrap();
        assert_eq!(rep.replacements, 1);

        let idx2 = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(idx2.paragraphs[0].final_text, "The rate  (p < 0.01) value1");
        assert!(idx2.math_spans.iter().all(|m| !m.wrapped_in_revision));
        assert!(validate_citations(&updated, &idx2).is_ok());
    }

    #[test]
    fn tracked_replace_inside_existing_ins_splits_cleanly() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:ins w:id="5" w:author="A" w:date="2026-11-01T00:00:00Z"><w:r><w:t>alpha beta gamma</w:t></w:r></w:ins>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let opts = EditOptions {
            track_changes: true,
            author: "B".to_string(),
            date_iso: Some("2026-11-30T00:00:00Z".to_string()),
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (updated, _) = edit_replace_text(
            doc,
            &idx,
            &ParaSelector::Index(0),
            "beta",
            "BETA",
            false,
            &opts,
        )
        .unwrap();
        let idx2 = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(idx2.paragraphs[0].final_text, "alpha BETA gamma");
        assert!(updated.contains("<w:del "));
        assert!(updated.contains("BETA"));
    }

    #[test]
    fn insert_paragraph_clones_style_and_table_checkbox_works() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="BodyText"/></w:pPr><w:r><w:rPr><w:sz w:val="22"/></w:rPr><w:t>First para</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:tcPr><w:tcW w:w="1000"/></w:tcPr><w:p><w:r><w:t>Item</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>□OptionA  □OptionB</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let opts = EditOptions {
            track_changes: false,
            author: "wordx".to_string(),
            date_iso: None,
            mode: RichMode::Plain,
            allow_citation_delete: false,
            word_diff: true,
            preserve_heading_props: false,
        };
        let (d1, _) = edit_insert_paragraph(
            doc,
            &idx,
            &ParaSelector::Anchor("First para".to_string()),
            false,
            "Second para",
            &opts,
        )
        .unwrap();
        let idx1 = DocumentIndex::parse(&d1).unwrap();
        assert_eq!(idx1.paragraphs.len(), 4);
        assert_eq!(idx1.paragraphs[1].style.as_deref(), Some("BodyText"));

        let (d2, _) = table_set_cell(&d1, &idx1, 0, 0, 0, "Mouse", &opts).unwrap();
        let idx2 = DocumentIndex::parse(&d2).unwrap();
        let (d3, _) =
            table_append_row(&d2, &idx2, 0, &["Stand".into(), "□OptionA".into()], &opts).unwrap();
        let idx3 = DocumentIndex::parse(&d3).unwrap();
        assert_eq!(idx3.tables[0].rows, 2);

        let (d4, _) = toggle_checkbox(&d1, &idx1, "OptionB", true, &opts).unwrap();
        let idx4 = DocumentIndex::parse(&d4).unwrap();
        assert!(idx4.paragraphs[3].final_text.contains("□OptionA  ☑OptionB"));
    }

    #[test]
    fn accept_all_detects_orphan_math_and_strips_comments() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:commentRangeStart w:id="1"/><w:del w:id="2" w:author="A" w:date="2026-11-01T00:00:00Z"><w:r><w:delText>Deleted sentence </w:delText></w:r></w:del><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath><w:commentRangeEnd w:id="1"/><w:r><w:commentReference w:id="1"/></w:r></w:p>"#,
            r#"<w:p><w:ins w:id="3" w:author="A" w:date="2026-11-01T00:00:00Z"><w:r><w:t>Kept  double.</w:t></w:r></w:ins></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let (accepted, rep) = accept_all_revisions(doc, &idx).unwrap();
        assert_eq!(rep.del_removed, 1);
        assert_eq!(rep.ins_unwrapped, 1);
        let codes: Vec<&str> = rep.hazards.iter().map(|h| h.code.as_str()).collect();
        assert!(codes.contains(&"H001"));
        assert!(codes.contains(&"H002"));

        let (stripped, c_cnt) = strip_comments_from_document_xml(&accepted).unwrap();
        assert_eq!(c_cnt, 3);
        let idx2 = DocumentIndex::parse(&stripped).unwrap();
        assert!(idx2.comment_refs.is_empty());
        assert_eq!(idx2.revision_stats.ins_count, 0);
        assert_eq!(idx2.revision_stats.del_count, 0);
    }

    #[test]
    fn format_text_preserves_superscript_omath_and_zotero_fields() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p>"#,
            r#"<w:r><w:rPr><w:color w:val="FF0000"/></w:rPr><w:t>Hello </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−1</w:t></w:r>"#,
            r#"<m:oMath><m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>Q</m:t></m:r></m:oMath>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1","citationItems":[{"id":1}]} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"</w:p><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="851" w:footer="992" w:gutter="0"/></w:sectPr></w:body></w:document>"#
        );
        assert_eq!(parse_font_size_pt("小四").unwrap(), 12.0);
        assert_eq!(parse_font_size_pt("五号").unwrap(), 10.5);

        let idx = DocumentIndex::parse(doc).unwrap();
        let (d1, rep) = format_text(
            doc,
            &idx,
            &ParaScope::All {
                include_tables: true,
            },
            &TextFormatSpec {
                font: Some("Times New Roman".to_string()),
                east_asia: Some("宋体".to_string()),
                size_pt: Some(parse_font_size_pt("小四").unwrap()),
                color: Some(normalize_color("black").unwrap()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep.items_updated, 3);
        assert!(d1.contains(r#"<w:rFonts w:ascii="Cambria Math""#));
        assert!(d1.contains(r#"<w:vertAlign w:val="superscript"/>"#));
        assert!(!d1.contains("FF0000"));
        assert!(d1.contains("000000"));
        // Superscript −1 run must not get w:eastAsia="宋体"
        assert!(!d1.contains(r#"w:eastAsia="宋体" w:hAnsi="Times New Roman" w:cs="Times New Roman"/><w:color w:val="000000"/><w:sz w:val="24"/><w:szCs w:val="24"/><w:vertAlign w:val="superscript"/>"#));
        let idx2 = DocumentIndex::parse(&d1).unwrap();
        assert!(validate_citations(&d1, &idx2).is_ok());
    }

    #[test]
    fn format_para_page_and_presets_preserve_existing_attrs_and_validate() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="afc"/><w:spacing w:before="120" w:line="240" w:lineRule="auto"/><w:rPr><w:ins w:id="7" w:author="A" w:date="2026-01-01T00:00:00Z"/></w:rPr><w:pPrChange w:id="8" w:author="A" w:date="2026-01-01T00:00:00Z"><w:pPr><w:pStyle w:val="OldStyle"/></w:pPr></w:pPrChange></w:pPr><w:r><w:t>Body text.</w:t></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="851" w:footer="992" w:gutter="0"/></w:sectPr>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let (d1, _) = format_para(
            doc,
            &idx,
            &ParaScope::Range(0, 1),
            &ParaFormatSpec {
                line_spacing: Some(LineSpacingSpec::parse("2.0").unwrap()),
                first_line: Some(IndentSpec::parse("2ch").unwrap()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(d1.contains(r#"w:before="120""#));
        assert!(d1.contains(r#"w:line="480""#));
        assert!(d1.contains(r#"w:firstLineChars="200""#));
        assert!(d1.contains(r#"<w:ins w:id="7""#));

        let (d2, _) = format_page(
            &d1,
            &PageLayoutSpec {
                paper: Some(PaperKind::Letter),
                orientation: Some(OrientationKind::Landscape),
                margin_top: Some(parse_length_twips("0.6in").unwrap()),
                line_numbers: Some(LineNumberMode::Continuous),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(d2.contains(r#"w:w="15840""#));
        assert!(d2.contains(r#"w:orient="landscape""#));
        assert!(d2.contains(r#"w:top="864""#));
        assert!(d2.contains(r#"w:header="851""#));
        assert!(d2.contains(r#"<w:lnNumType w:countBy="1" w:restart="continuous"/>"#));

        let (d3, _) = format_preset(doc, FormatPreset::NatureCoverLetter).unwrap();
        assert!(d3.contains(r#"w:val="21""#));
        assert!(d3.contains(r#"w:top="864""#));
        assert!(DocumentIndex::parse(&d3).is_ok());
    }

    #[test]
    fn utf8_cjk_unicode_parity_across_zero_alloc_review_modules() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
            r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" "#,
            r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
            r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" "#,
            r#"xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">"#,
            r#"<w:body>"#,
            r#"<w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:rPr><w:rFonts w:ascii="宋体" w:hAnsi="宋体"/><w:sz w:val="24"/><w:color w:val="1F4E79"/></w:rPr><w:t>图1：环流诊断（Δψ）</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="914400" cy="457200"/><wp:docPr id="1" name="图一" descr="哈德里环流示意图"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:blipFill><a:blip r:embed="rId1"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:tcPr><w:tcW w:w="2400" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>指标</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:footnoteReference w:id="2"/></w:r></w:p>"#,
            r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>"#,
            r#"</w:body></w:document>"#
        );
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/图1.png"/></Relationships>"#;
        let styles = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="CNHead"><w:name w:val="标题 1"/></w:style></w:styles>"#;
        let notes = r#"<?xml version="1.0" encoding="UTF-8"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:type="separator" w:id="0"><w:p/></w:footnote><w:footnote w:id="2"><w:p><w:r><w:t>中文脚注说明</w:t></w:r></w:p></w:footnote></w:footnotes>"#;
        let core = r#"<?xml version="1.0" encoding="UTF-8"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:creator>研究者甲</dc:creator></cp:coreProperties>"#;

        let figs = list_figures(doc, Some(rels)).unwrap();
        assert_eq!(figs.len(), 1);
        assert_eq!(figs[0].name.as_deref(), Some("图一"));
        assert_eq!(figs[0].descr.as_deref(), Some("哈德里环流示意图"));
        assert_eq!(figs[0].media_target.as_deref(), Some("word/media/图1.png"));
        assert_eq!(figs[0].cx_emu, Some(914400));

        let updated_styles = create_or_update_style(
            styles,
            &StyleSpec {
                style_id: "CNHead".to_string(),
                style_type: "paragraph".to_string(),
                east_asia_font: Some("黑体".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(updated_styles.contains("黑体"));

        let idx = DocumentIndex::parse(doc).unwrap();
        let fmt = inspect_formatting(doc, &idx, None).unwrap();
        assert_eq!(fmt.font_counts.get("宋体"), Some(&1));

        let (tbl_doc, tbl_rep) = table_set_props(
            doc,
            0,
            &TablePropsSpec {
                cant_split: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(tbl_doc.contains("<w:cantSplit/>"));
        assert!(tbl_rep.replacements >= 1);

        let sections = list_sections(doc).unwrap();
        assert_eq!(sections.len(), 1);

        let fn_items = list_notes(notes, doc, NoteKind::Footnote).unwrap();
        assert_eq!(fn_items.len(), 1);
        assert_eq!(fn_items[0].text, "中文脚注说明");

        let meta = inspect_metadata(Some(core), None).unwrap();
        assert_eq!(meta.creator.as_deref(), Some("研究者甲"));
        let media = audit_media_references(
            &[("word/media/图1.png".to_string(), 123)],
            &[("word/document.xml", doc)],
            &[("word/_rels/document.xml.rels", rels)],
        )
        .unwrap();
        assert!(media.unused_media_parts.is_empty());
        assert!(
            find_duplicate_docpr_ids(&[("word/document.xml", doc)])
                .unwrap()
                .is_empty()
        );
        let sec = audit_package_security(
            &["word/document.xml".to_string()],
            &[("word/document.xml", doc)],
            &[("word/_rels/document.xml.rels", rels)],
        )
        .unwrap();
        assert!(sec.is_clean);
    }
}
