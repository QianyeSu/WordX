use std::collections::HashSet;

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde::{Deserialize, Serialize};
use wordx_span::{ByteSpan, DocumentIndex, PatchSet, RunBuilder};

use crate::CiteError;
use crate::detect::{CitationKind, classify_instr};

/// Filter specifying which citation manager fields should be converted to static text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnlinkScope {
    All,
    Zotero,
    EndNote,
    Mendeley,
    NoteExpress,
}

impl UnlinkScope {
    pub fn matches(self, kind: CitationKind) -> bool {
        match self {
            Self::All => kind.is_citation_or_bib(),
            Self::Zotero => matches!(kind, CitationKind::ZoteroItem | CitationKind::ZoteroBibl),
            Self::EndNote => matches!(
                kind,
                CitationKind::EndNoteCite | CitationKind::EndNoteReflist
            ),
            Self::Mendeley => {
                matches!(
                    kind,
                    CitationKind::MendeleyLegacy | CitationKind::MendeleySdt
                )
            }
            Self::NoteExpress => matches!(
                kind,
                CitationKind::NoteExpressRef | CitationKind::NoteExpressBib
            ),
        }
    }
}

/// Summary of unlinked fields/controls.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnlinkReport {
    pub fields_unlinked: usize,
    pub sdt_unlinked: usize,
}

/// Extended summary of unlinked fields, SDT controls, `ZOTERO_BREF_*` bookmarks,
/// and `ZOTERO_PREF_*` custom properties.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnlinkFullReport {
    pub fields_unlinked: usize,
    pub sdt_unlinked: usize,
    pub bookmarks_unlinked: usize,
    pub prefs_removed: usize,
}

/// Surgically unlinks live citation/bibliography fields into static formatted runs
/// (preserving superscripts and paragraph styling 1:1) using descending byte spans.
pub fn unlink_citations(
    xml: &str,
    index: &DocumentIndex,
    scope: UnlinkScope,
) -> Result<(String, UnlinkReport), CiteError> {
    let mut patches = PatchSet::new();
    let mut occupied = Vec::new();
    let fields_unlinked = collect_field_patches(xml, index, scope, &mut patches, &mut occupied)?;
    let sdt_unlinked = unwrap_mendeley_sdts(xml, index, scope, &mut patches, &mut occupied);

    let updated = patches.apply(xml)?;
    Ok((
        updated,
        UnlinkReport {
            fields_unlinked,
            sdt_unlinked,
        },
    ))
}

/// Surgically unlinks live citation/bibliography fields, Mendeley SDT controls, and
/// (when `scope` is `UnlinkScope::Zotero` or `UnlinkScope::All`) `ZOTERO_BREF_*`
/// bookmark wrappers while keeping formatted `<w:r>` runs intact 1:1.
pub fn unlink_citations_full(
    xml: &str,
    index: &DocumentIndex,
    scope: UnlinkScope,
) -> Result<(String, UnlinkFullReport), CiteError> {
    let mut patches = PatchSet::new();
    let mut occupied_spans = Vec::new();
    let fields_unlinked =
        collect_field_patches(xml, index, scope, &mut patches, &mut occupied_spans)?;

    let unlink_brefs = matches!(scope, UnlinkScope::Zotero | UnlinkScope::All);
    let mut bref_scan = if unlink_brefs {
        scan_zotero_bref_bookmarks(xml)?
    } else {
        ZoteroBrefScan::default()
    };

    let sdt_unlinked = unwrap_mendeley_sdts(xml, index, scope, &mut patches, &mut occupied_spans);

    if !bref_scan.tag_spans.is_empty() {
        bref_scan.tag_spans.sort_by_key(|s| (s.start, s.end));
        bref_scan.tag_spans.dedup();
        for bm_span in bref_scan.tag_spans {
            if !occupied_spans.iter().any(|s| spans_overlap(*s, bm_span)) {
                patches.delete(bm_span);
                occupied_spans.push(bm_span);
            }
        }
    }

    let report = UnlinkFullReport {
        fields_unlinked,
        sdt_unlinked,
        bookmarks_unlinked: bref_scan.bookmarks_unlinked,
        prefs_removed: 0,
    };

    if patches.is_empty() {
        return Ok((xml.to_string(), report));
    }

    let updated = patches.apply(xml)?;
    Ok((updated, report))
}

fn unwrap_mendeley_sdts(
    xml: &str,
    index: &DocumentIndex,
    scope: UnlinkScope,
    patches: &mut PatchSet,
    occupied: &mut Vec<ByteSpan>,
) -> usize {
    if !scope.matches(CitationKind::MendeleySdt) {
        return 0;
    }
    let mut sdt_unlinked = 0usize;
    for sdt_span in &index.sdt_citation_spans {
        let slice = sdt_span.slice(xml);
        if let Some((gt, close)) = extract_sdt_content_bounds(slice) {
            let head = ByteSpan {
                start: sdt_span.start,
                end: sdt_span.start + gt,
            };
            let tail = ByteSpan {
                start: sdt_span.start + close,
                end: sdt_span.end,
            };
            if !occupied.iter().any(|s| spans_overlap(*s, head))
                && !occupied.iter().any(|s| spans_overlap(*s, tail))
            {
                patches.delete(head);
                patches.delete(tail);
                occupied.push(head);
                occupied.push(tail);
                sdt_unlinked += 1;
            }
        }
    }
    sdt_unlinked
}

fn collect_field_patches(
    xml: &str,
    index: &DocumentIndex,
    scope: UnlinkScope,
    patches: &mut PatchSet,
    deleted_spans: &mut Vec<ByteSpan>,
) -> Result<usize, CiteError> {
    let mut fields_unlinked = 0usize;
    for field in &index.fields {
        let kind = classify_instr(&field.instr_text);
        if !scope.matches(kind) {
            continue;
        }
        if !field.balanced {
            return Err(CiteError::UnbalancedField(field.index));
        }
        match (field.separate_run_span, field.end_run_span) {
            (Some(sep), Some(end)) => {
                let is_fld_simple = field
                    .full_span
                    .slice(xml)
                    .trim_start()
                    .starts_with("<w:fldSimple");
                if is_fld_simple && field.begin_run_span.end > sep.start {
                    // `<w:fldSimple ...>...</w:fldSimple>`: delete open and close tags only.
                    let head = ByteSpan {
                        start: field.begin_run_span.start,
                        end: sep.end,
                    };
                    push_delete_if_unoccupied(head, patches, deleted_spans);
                    push_delete_if_unoccupied(end, patches, deleted_spans);
                } else {
                    // Complex field: delete fldChar runs and instruction runs while preserving
                    // interleaved comment markers, bookmark anchors, and co-located run content.
                    let mut fld_runs = Vec::with_capacity(3);
                    fld_runs.push(field.begin_run_span);
                    if !fld_runs.contains(&sep) {
                        fld_runs.push(sep);
                    }
                    if !fld_runs.contains(&end) {
                        fld_runs.push(end);
                    }
                    for r_span in fld_runs {
                        delete_fldchar_run_preserving_markers(xml, r_span, patches, deleted_spans)?;
                    }
                    if field.begin_run_span.end < sep.start {
                        delete_instr_runs_preserving_markers(
                            xml,
                            ByteSpan {
                                start: field.begin_run_span.end,
                                end: sep.start,
                            },
                            patches,
                            deleted_spans,
                        )?;
                    }
                }
                fields_unlinked += 1;
            }
            (None, Some(_)) => {
                let recovered = if kind == CitationKind::EndNoteCite {
                    recover_endnote_display_text_for_unlink(xml, field)
                } else {
                    None
                };
                let rebuilt = if let Some((text, is_sup)) = recovered {
                    let run_style =
                        crate::bib_sync::extract_field_run_style(field.full_span.slice(xml));
                    RunBuilder::from_style(&text, &run_style)
                        .superscript(is_sup)
                        .build_xml()
                } else {
                    String::new()
                };
                let field_slice = field.full_span.slice(xml);
                let replacement = preserve_unlink_markers(
                    field_slice,
                    rebuilt,
                    matches!(scope, UnlinkScope::Zotero | UnlinkScope::All),
                )?;
                if replacement.is_empty() {
                    patches.delete(field.full_span);
                } else {
                    patches.replace(field.full_span, replacement);
                }
                deleted_spans.push(field.full_span);
                fields_unlinked += 1;
            }
            _ => return Err(CiteError::UnbalancedField(field.index)),
        }
    }
    Ok(fields_unlinked)
}

fn push_delete_if_unoccupied(
    sp: ByteSpan,
    patches: &mut PatchSet,
    deleted_spans: &mut Vec<ByteSpan>,
) {
    if !deleted_spans.iter().any(|d| spans_overlap(*d, sp)) {
        patches.delete(sp);
        deleted_spans.push(sp);
    }
}

fn delete_fldchar_run_preserving_markers(
    xml: &str,
    run_span: ByteSpan,
    patches: &mut PatchSet,
    deleted_spans: &mut Vec<ByteSpan>,
) -> Result<(), CiteError> {
    delete_instr_runs_preserving_markers(xml, run_span, patches, deleted_spans)
}

struct RevWrapperFrame {
    start: usize,
    has_kept_child: bool,
    had_deleted_instr: bool,
    pending_deletes: Vec<ByteSpan>,
}

fn record_instr_delete(
    sp: ByteSpan,
    mark_kept: bool,
    rev_stack: &mut [RevWrapperFrame],
    patches: &mut PatchSet,
    deleted_spans: &mut Vec<ByteSpan>,
) {
    if let Some(frame) = rev_stack.last_mut() {
        frame.pending_deletes.push(sp);
        frame.had_deleted_instr = true;
        if mark_kept {
            frame.has_kept_child = true;
        }
    } else {
        push_delete_if_unoccupied(sp, patches, deleted_spans);
    }
}

fn delete_instr_runs_preserving_markers(
    xml: &str,
    region: ByteSpan,
    patches: &mut PatchSet,
    deleted_spans: &mut Vec<ByteSpan>,
) -> Result<(), CiteError> {
    let slice = region.slice(xml);
    let mut reader = Reader::from_str(slice);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = false;

    let mut fallback_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut run_depth = 0usize;
    let mut run_start = 0usize;
    let mut rpr_depth = 0usize;
    let mut run_has_non_instr = false;
    let mut target_start: Option<usize> = None;
    let mut target_spans: Vec<ByteSpan> = Vec::new();
    let mut rev_stack: Vec<RevWrapperFrame> = Vec::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| wordx_span::SpanError::XmlParse {
                offset: region.start + ev_start,
                detail: e.to_string(),
            })?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    if fallback_depth == 0
                        && txbx_depth == 0
                        && run_depth == 0
                        && let Some(frame) = rev_stack.last_mut()
                    {
                        frame.has_kept_child = true;
                    }
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qname == "w:txbxContent" {
                    if txbx_depth == 0
                        && run_depth == 0
                        && let Some(frame) = rev_stack.last_mut()
                    {
                        frame.has_kept_child = true;
                    }
                    txbx_depth += 1;
                    continue;
                }
                if txbx_depth > 0 {
                    continue;
                }
                match qname {
                    "w:del" | "w:ins" | "w:moveFrom" | "w:moveTo" if run_depth == 0 => {
                        rev_stack.push(RevWrapperFrame {
                            start: ev_start,
                            has_kept_child: false,
                            had_deleted_instr: false,
                            pending_deletes: Vec::new(),
                        });
                    }
                    "w:r" => {
                        if run_depth == 0 {
                            run_depth = 1;
                            run_start = ev_start;
                            rpr_depth = 0;
                            run_has_non_instr = false;
                            target_start = None;
                            target_spans.clear();
                        } else {
                            run_depth += 1;
                            if rpr_depth == 0 && target_start.is_none() {
                                run_has_non_instr = true;
                            }
                        }
                    }
                    "w:rPr" if run_depth == 1 => {
                        rpr_depth += 1;
                    }
                    "w:instrText" | "w:delInstrText" | "w:fldChar"
                        if run_depth == 1 && rpr_depth == 0 =>
                    {
                        if target_start.is_none() {
                            target_start = Some(ev_start);
                        }
                    }
                    _ if run_depth == 1 && rpr_depth == 0 && target_start.is_none() => {
                        run_has_non_instr = true;
                    }
                    _ if run_depth == 0 => {
                        if let Some(frame) = rev_stack.last_mut() {
                            frame.has_kept_child = true;
                        }
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || txbx_depth > 0 {
                    continue;
                }
                if run_depth == 0 {
                    if let Some(frame) = rev_stack.last_mut() {
                        frame.has_kept_child = true;
                    }
                    continue;
                }
                if run_depth != 1 || rpr_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    "w:instrText" | "w:delInstrText" | "w:fldChar" if target_start.is_none() => {
                        target_spans.push(ByteSpan {
                            start: region.start + ev_start,
                            end: region.start + ev_end,
                        });
                    }
                    "w:rPr" => {}
                    _ if target_start.is_none() => {
                        run_has_non_instr = true;
                    }
                    _ => {}
                }
            }
            Event::Text(ref e) if fallback_depth == 0 && txbx_depth == 0 && run_depth == 0 => {
                if !e.xml10_content().trim().is_empty()
                    && let Some(frame) = rev_stack.last_mut()
                {
                    frame.has_kept_child = true;
                }
            }
            Event::CData(ref e) if fallback_depth == 0 && txbx_depth == 0 && run_depth == 0 => {
                if !e.as_ref().trim().is_empty()
                    && let Some(frame) = rev_stack.last_mut()
                {
                    frame.has_kept_child = true;
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qname == "w:txbxContent" {
                    txbx_depth = txbx_depth.saturating_sub(1);
                    continue;
                }
                if txbx_depth > 0 {
                    continue;
                }
                match qname {
                    "w:del" | "w:ins" | "w:moveFrom" | "w:moveTo" if run_depth == 0 => {
                        if let Some(frame) = rev_stack.pop() {
                            if !frame.has_kept_child && frame.had_deleted_instr {
                                let outer = ByteSpan {
                                    start: region.start + frame.start,
                                    end: region.start + ev_end,
                                };
                                record_instr_delete(
                                    outer,
                                    false,
                                    &mut rev_stack,
                                    patches,
                                    deleted_spans,
                                );
                            } else if let Some(parent) = rev_stack.last_mut() {
                                parent.pending_deletes.extend(frame.pending_deletes);
                                parent.has_kept_child = true;
                                if frame.had_deleted_instr {
                                    parent.had_deleted_instr = true;
                                }
                            } else {
                                for sp in frame.pending_deletes {
                                    push_delete_if_unoccupied(sp, patches, deleted_spans);
                                }
                            }
                        }
                    }
                    "w:rPr" if run_depth == 1 && rpr_depth > 0 => {
                        rpr_depth = rpr_depth.saturating_sub(1);
                    }
                    "w:instrText" | "w:delInstrText" | "w:fldChar"
                        if run_depth == 1 && rpr_depth == 0 =>
                    {
                        if let Some(ts) = target_start.take() {
                            target_spans.push(ByteSpan {
                                start: region.start + ts,
                                end: region.start + ev_end,
                            });
                        }
                    }
                    "w:r" if run_depth > 0 => {
                        if run_depth == 1 {
                            if !target_spans.is_empty() {
                                if !run_has_non_instr {
                                    let sp = ByteSpan {
                                        start: region.start + run_start,
                                        end: region.start + ev_end,
                                    };
                                    record_instr_delete(
                                        sp,
                                        false,
                                        &mut rev_stack,
                                        patches,
                                        deleted_spans,
                                    );
                                } else {
                                    for &sp in &target_spans {
                                        record_instr_delete(
                                            sp,
                                            true,
                                            &mut rev_stack,
                                            patches,
                                            deleted_spans,
                                        );
                                    }
                                }
                            } else if let Some(frame) = rev_stack.last_mut() {
                                frame.has_kept_child = true;
                            }
                            run_depth = 0;
                            rpr_depth = 0;
                            target_start = None;
                            target_spans.clear();
                        } else {
                            run_depth -= 1;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    for frame in rev_stack {
        for sp in frame.pending_deletes {
            push_delete_if_unoccupied(sp, patches, deleted_spans);
        }
    }
    Ok(())
}

fn preserve_unlink_markers(
    field_slice: &str,
    rebuilt: String,
    strip_zotero_bref: bool,
) -> Result<String, CiteError> {
    if !strip_zotero_bref || !field_slice.contains("ZOTERO_BREF_") {
        return Ok(crate::bib_sync::preserve_markers_around_field(
            field_slice,
            rebuilt,
        ));
    }
    let scan = scan_zotero_bref_bookmarks(field_slice)?;
    if scan.tag_spans.is_empty() {
        return Ok(crate::bib_sync::preserve_markers_around_field(
            field_slice,
            rebuilt,
        ));
    }
    let mut spans = scan.tag_spans;
    spans.sort_by_key(|s| (s.start, s.end));
    spans.dedup();
    let mut cleaned = String::with_capacity(field_slice.len());
    let mut cursor = 0usize;
    for sp in spans {
        if sp.start >= cursor && sp.end <= field_slice.len() {
            cleaned.push_str(&field_slice[cursor..sp.start]);
            cursor = sp.end;
        }
    }
    cleaned.push_str(&field_slice[cursor..]);
    Ok(crate::bib_sync::preserve_markers_around_field(
        &cleaned, rebuilt,
    ))
}

fn recover_endnote_display_text_for_unlink(
    xml: &str,
    field: &wordx_span::FieldSpan,
) -> Option<(String, bool)> {
    let (visible, visible_sup) = extract_visible_wt_text(field.full_span.slice(xml));
    if !visible.trim().is_empty() {
        return Some((visible, visible_sup));
    }
    let parsed =
        crate::endnote::parse_endnote_en_cite_field(&field.instr_text, field.fld_data.as_deref())
            .ok()?;
    crate::endnote::synthesize_endnote_display_text(&parsed).map(|t| (t, false))
}

fn extract_visible_wt_text(fragment: &str) -> (String, bool) {
    let wrapped = format!("<w:p>{fragment}</w:p>");
    let mut reader = Reader::from_str(&wrapped);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = false;
    let mut out = String::new();
    let mut any_sup = false;
    let mut run_depth = 0usize;
    let mut run_is_sup = false;
    let mut run_has_wt = false;
    let mut in_wt = false;
    let mut del_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut pr_change_depth = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth += 1,
                _ if fallback_depth > 0 => {}
                "w:txbxContent" => txbx_depth += 1,
                _ if txbx_depth > 0 => {}
                "w:del" | "w:moveFrom" => del_depth += 1,
                _ if del_depth > 0 => {}
                "w:rPrChange" | "w:pPrChange" => pr_change_depth += 1,
                _ if pr_change_depth > 0 => {}
                "w:r" => {
                    if run_depth == 0 {
                        run_depth = 1;
                        run_is_sup = false;
                        run_has_wt = false;
                    } else {
                        run_depth += 1;
                    }
                }
                "w:vertAlign" if run_depth == 1 => {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "w:val"
                            && attr.value.trim().eq_ignore_ascii_case("superscript")
                        {
                            run_is_sup = true;
                        }
                    }
                }
                "w:t" if run_depth == 1 => {
                    in_wt = true;
                    run_has_wt = true;
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) => {
                if run_depth == 1
                    && fallback_depth == 0
                    && txbx_depth == 0
                    && del_depth == 0
                    && pr_change_depth == 0
                    && e.name().as_ref() == "w:vertAlign"
                {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "w:val"
                            && attr.value.trim().eq_ignore_ascii_case("superscript")
                        {
                            run_is_sup = true;
                        }
                    }
                }
            }
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth = fallback_depth.saturating_sub(1),
                _ if fallback_depth > 0 => {}
                "w:txbxContent" => txbx_depth = txbx_depth.saturating_sub(1),
                _ if txbx_depth > 0 => {}
                "w:del" | "w:moveFrom" => del_depth = del_depth.saturating_sub(1),
                _ if del_depth > 0 => {}
                "w:rPrChange" | "w:pPrChange" => {
                    pr_change_depth = pr_change_depth.saturating_sub(1);
                }
                _ if pr_change_depth > 0 => {}
                "w:t" => in_wt = false,
                "w:r" if run_depth > 0 => {
                    if run_depth == 1 {
                        if run_has_wt && run_is_sup {
                            any_sup = true;
                        }
                        run_depth = 0;
                        run_is_sup = false;
                        run_has_wt = false;
                    } else {
                        run_depth -= 1;
                    }
                }
                _ => {}
            },
            Ok(Event::Text(ref e))
                if in_wt
                    && fallback_depth == 0
                    && txbx_depth == 0
                    && del_depth == 0
                    && pr_change_depth == 0 =>
            {
                out.push_str(&e.xml10_content());
            }
            Ok(Event::CData(ref e))
                if in_wt
                    && fallback_depth == 0
                    && txbx_depth == 0
                    && del_depth == 0
                    && pr_change_depth == 0 =>
            {
                out.push_str(e.as_ref());
            }
            Ok(Event::GeneralRef(ref e))
                if in_wt
                    && fallback_depth == 0
                    && txbx_depth == 0
                    && del_depth == 0
                    && pr_change_depth == 0 =>
            {
                if let Ok(t) = wordx_span::decode_general_ref(e) {
                    out.push_str(&t);
                }
            }
            _ => {}
        }
    }
    (out, any_sup)
}

#[derive(Default)]
struct ZoteroBrefScan {
    bookmarks_unlinked: usize,
    tag_spans: Vec<ByteSpan>,
}

fn scan_zotero_bref_bookmarks(xml: &str) -> Result<ZoteroBrefScan, CiteError> {
    if !xml.contains("ZOTERO_BREF_") {
        return Ok(ZoteroBrefScan::default());
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut fallback_depth = 0usize;
    let mut move_from_depth = 0usize;
    let mut zotero_bref_ids: HashSet<String> = HashSet::new();
    let mut non_bref_ids: HashSet<String> = HashSet::new();
    let mut start_spans: Vec<ByteSpan> = Vec::new();
    let mut end_candidates: Vec<(String, ByteSpan)> = Vec::new();
    let mut open_start: Option<(usize, Option<String>, bool)> = None;
    let mut open_end: Option<(usize, Option<String>)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| wordx_span::SpanError::XmlParse {
                offset: ev_start,
                detail: e.to_string(),
            })?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if e.name().as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if e.name().as_ref() == "w:moveFrom" {
                    move_from_depth += 1;
                    continue;
                }
                if move_from_depth > 0 {
                    continue;
                }
                match e.local_name().as_ref() {
                    "bookmarkStart" => {
                        let (id, is_bref) = extract_bookmark_start_meta(e);
                        open_start = Some((ev_start, id, is_bref));
                    }
                    "bookmarkEnd" => {
                        open_end = Some((ev_start, extract_bookmark_id(e)));
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || move_from_depth > 0 {
                    continue;
                }
                match e.local_name().as_ref() {
                    "bookmarkStart" => {
                        let (id, is_bref) = extract_bookmark_start_meta(e);
                        record_bookmark_start(
                            ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                            id,
                            is_bref,
                            &mut start_spans,
                            &mut zotero_bref_ids,
                            &mut non_bref_ids,
                        );
                    }
                    "bookmarkEnd" => {
                        if let Some(id) = extract_bookmark_id(e) {
                            end_candidates.push((
                                id,
                                ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                            ));
                        }
                    }
                    _ => {}
                }
            }
            Event::End(ref e) => {
                if e.name().as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if e.name().as_ref() == "w:moveFrom" {
                    move_from_depth = move_from_depth.saturating_sub(1);
                    continue;
                }
                if move_from_depth > 0 {
                    continue;
                }
                match e.local_name().as_ref() {
                    "bookmarkStart" => {
                        if let Some((start, id, is_bref)) = open_start.take() {
                            record_bookmark_start(
                                ByteSpan { start, end: ev_end },
                                id,
                                is_bref,
                                &mut start_spans,
                                &mut zotero_bref_ids,
                                &mut non_bref_ids,
                            );
                        }
                    }
                    "bookmarkEnd" => {
                        if let Some((start, Some(id))) = open_end.take() {
                            end_candidates.push((id, ByteSpan { start, end: ev_end }));
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    let bookmarks_unlinked = start_spans.len();
    let mut tag_spans = start_spans;
    for (id, span) in end_candidates {
        if zotero_bref_ids.contains(&id) && !non_bref_ids.contains(&id) {
            tag_spans.push(span);
        }
    }

    Ok(ZoteroBrefScan {
        bookmarks_unlinked,
        tag_spans,
    })
}

fn record_bookmark_start(
    span: ByteSpan,
    id: Option<String>,
    is_bref: bool,
    start_spans: &mut Vec<ByteSpan>,
    zotero_bref_ids: &mut HashSet<String>,
    non_bref_ids: &mut HashSet<String>,
) {
    if is_bref {
        start_spans.push(span);
        if let Some(id) = id {
            zotero_bref_ids.insert(id);
        }
    } else if let Some(id) = id {
        non_bref_ids.insert(id);
    }
}

fn extract_bookmark_start_meta(e: &BytesStart<'_>) -> (Option<String>, bool) {
    let mut id = None;
    let mut is_bref = false;
    for attr in e.attributes().flatten() {
        match attr.key.local_name().as_ref() {
            "id" => {
                let val = attr
                    .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| attr.value.to_string());
                id = Some(val);
            }
            "name" => {
                is_bref = match attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                    Ok(cow) => cow.starts_with("ZOTERO_BREF_"),
                    Err(_) => attr.value.starts_with("ZOTERO_BREF_"),
                };
            }
            _ => {}
        }
    }
    (id, is_bref)
}

fn extract_bookmark_id(e: &BytesStart<'_>) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.local_name().as_ref() == "id" {
            let val = attr
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| attr.value.to_string());
            return Some(val);
        }
    }
    None
}

fn spans_overlap(a: ByteSpan, b: ByteSpan) -> bool {
    a.start < b.end && b.start < a.end
}

fn extract_sdt_content_bounds(sdt_xml: &str) -> Option<(usize, usize)> {
    let open = sdt_xml.find("<w:sdtContent")?;
    let gt = sdt_xml[open..].find('>')? + open + 1;
    let close = sdt_xml.rfind("</w:sdtContent>")?;
    if gt <= close { Some((gt, close)) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::custom_props::remove_zotero_prefs;

    fn wrap_doc(body: &str) -> String {
        format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{body}</w:document>"#
        )
    }

    #[test]
    fn unlinks_zotero_bref_bookmarks_preserving_nested_superscript_runs() {
        let doc = wrap_doc(concat!(
            "<w:body><w:p>",
            r#"<w:bookmarkStart w:id="0" w:name="_GoBack"/>"#,
            r#"<w:r><w:t>Climate change</w:t></w:r>"#,
            r#"<w:bookmarkEnd w:id="0"/>"#,
            r#"<w:bookmarkStart w:id="1" w:name="ZOTERO_BREF_aBcDeF123456"/>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Times New Roman"/><w:vertAlign w:val="superscript"/></w:rPr><w:t>1,2</w:t></w:r>"#,
            r#"<w:bookmarkEnd w:id="1"/>"#,
            r#"<w:r><w:t>.</w:t></w:r>"#,
            "</w:p></w:body>",
        ));
        let idx = DocumentIndex::parse(&doc).unwrap();
        let (unlinked, rep) = unlink_citations_full(&doc, &idx, UnlinkScope::Zotero).unwrap();

        assert_eq!(rep.fields_unlinked, 0);
        assert_eq!(rep.sdt_unlinked, 0);
        assert_eq!(rep.bookmarks_unlinked, 1);
        assert_eq!(rep.prefs_removed, 0);
        assert!(!unlinked.contains("ZOTERO_BREF_"));
        assert!(!unlinked.contains(r#"w:id="1""#));
        assert!(unlinked.contains(r#"w:name="_GoBack""#));
        assert!(unlinked.contains(r#"<w:vertAlign w:val="superscript"/>"#));

        let idx2 = DocumentIndex::parse(&unlinked).unwrap();
        assert_eq!(idx2.paragraphs[0].plain_text, "Climate change1,2.");
    }

    #[test]
    fn unlinks_zotero_bref_wrapping_and_inside_zotero_fields_without_overlap() {
        // 1. ZOTERO_BREF wraps an entire ADDIN ZOTERO_ITEM field
        let wrapped_field = concat!(
            r#"<w:bookmarkStart w:id="10" w:name="ZOTERO_BREF_wrap01"/>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1"} </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:bookmarkEnd w:id="10"/>"#,
        );
        // 2. ZOTERO_BREF sits inside the display segment of an ADDIN ZOTERO_ITEM field
        let inner_disp_field = concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c2"} </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:bookmarkStart w:id="11" w:name="ZOTERO_BREF_disp02"/>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r>"#,
            r#"<w:bookmarkEnd w:id="11"/>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        );
        // 3. ZOTERO_BREF sits inside the instruction segment (deleted range) of an ADDIN ZOTERO_ITEM field
        let inner_instr_field = concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:bookmarkStart w:id="12" w:name="ZOTERO_BREF_instr03"/>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c3"} </w:instrText></w:r>"#,
            r#"<w:bookmarkEnd w:id="12"/>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>3</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        );

        let doc = wrap_doc(&format!(
            "<w:body><w:p><w:r><w:t>Refs </w:t></w:r>{wrapped_field}<w:r><w:t>,</w:t></w:r>{inner_disp_field}<w:r><w:t>,</w:t></w:r>{inner_instr_field}</w:p></w:body>"
        ));
        let idx = DocumentIndex::parse(&doc).unwrap();
        let (unlinked, rep) = unlink_citations_full(&doc, &idx, UnlinkScope::All).unwrap();

        assert_eq!(rep.fields_unlinked, 3);
        assert_eq!(rep.bookmarks_unlinked, 3);
        assert!(!unlinked.contains("ZOTERO_BREF_"));
        assert!(!unlinked.contains("bookmarkStart"));
        assert!(!unlinked.contains("bookmarkEnd"));

        let idx2 = DocumentIndex::parse(&unlinked).unwrap();
        assert_eq!(idx2.fields.len(), 0);
        assert_eq!(idx2.paragraphs[0].plain_text, "Refs 1,2,3");
    }

    #[test]
    fn endnote_scope_does_not_touch_zotero_bref_bookmarks() {
        let en_xml = concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Smith&lt;/Author&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>(Smith, 2020)</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        );
        let doc = wrap_doc(&format!(
            concat!(
                "<w:body><w:p>",
                r#"<w:bookmarkStart w:id="7" w:name="ZOTERO_BREF_keep7"/>"#,
                r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r>"#,
                r#"<w:bookmarkEnd w:id="7"/>"#,
                r#"<w:r><w:t xml:space="preserve"> </w:t></w:r>"#,
                "{}",
                "</w:p></w:body>",
            ),
            en_xml
        ));
        let idx = DocumentIndex::parse(&doc).unwrap();
        let (unlinked, rep) = unlink_citations_full(&doc, &idx, UnlinkScope::EndNote).unwrap();

        assert_eq!(rep.fields_unlinked, 1);
        assert_eq!(rep.bookmarks_unlinked, 0);
        assert!(unlinked.contains(r#"w:name="ZOTERO_BREF_keep7""#));
        assert!(unlinked.contains(r#"<w:bookmarkEnd w:id="7"/>"#));
        assert!(unlinked.contains("(Smith, 2020)"));
        assert!(!unlinked.contains("ADDIN EN.CITE"));
    }

    #[test]
    fn unlink_full_with_remove_zotero_prefs_cleans_both_document_and_custom_xml() {
        let doc = wrap_doc(concat!(
            "<w:body><w:p>",
            r#"<w:bookmarkStart w:id="3" w:name="ZOTERO_BREF_xyz"/>"#,
            r#"<w:r><w:t>1</w:t></w:r>"#,
            r#"<w:bookmarkEnd w:id="3"/>"#,
            "</w:p></w:body>",
        ));
        let custom_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">"#,
            r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="ZOTERO_PREF_1"><vt:lpwstr>payload</vt:lpwstr></property>"#,
            r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="3" name="KeepProp"><vt:lpwstr>ok</vt:lpwstr></property>"#,
            r#"</Properties>"#,
        );

        let idx = DocumentIndex::parse(&doc).unwrap();
        let (doc_out, mut rep) = unlink_citations_full(&doc, &idx, UnlinkScope::Zotero).unwrap();
        let (custom_out, prefs_removed) = remove_zotero_prefs(custom_xml).unwrap();
        rep.prefs_removed = prefs_removed;

        assert_eq!(rep.bookmarks_unlinked, 1);
        assert_eq!(rep.prefs_removed, 1);
        assert!(!doc_out.contains("ZOTERO_BREF_"));
        assert!(!custom_out.contains("ZOTERO_PREF_1"));
        assert!(custom_out.contains("KeepProp"));
    }

    #[test]
    fn unlink_recovers_endnote_display_when_separate_missing() {
        let doc = wrap_doc(concat!(
            "<w:body>",
            // Case 1: missing separate with inline <w:t>(NoSep, 2022)</w:t>
            r#"<w:p><w:r><w:t xml:space="preserve">See </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;NoSep&lt;/Author&gt;&lt;Year&gt;2022&lt;/Year&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>(NoSep, 2022)</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:r><w:t>.</w:t></w:r></w:p>"#,
            // Case 2: missing separate and no <w:t>, recovers <DisplayText> (with <style>)
            r#"<w:p><w:r><w:t xml:space="preserve">Ref </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Smith&lt;/Author&gt;&lt;Year&gt;2024&lt;/Year&gt;&lt;DisplayText&gt;&lt;style face="superscript"&gt;1&lt;/style&gt;&lt;/DisplayText&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:r><w:t>.</w:t></w:r></w:p>"#,
            // Case 3: missing separate and genuinely empty metadata deletes cleanly
            r#"<w:p><w:r><w:t xml:space="preserve">Empty </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText> ADDIN EN.CITE </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:r><w:t>end.</w:t></w:r></w:p>"#,
            "</w:body>",
        ));
        let idx = DocumentIndex::parse(&doc).unwrap();
        let (unlinked, rep) = unlink_citations(&doc, &idx, UnlinkScope::EndNote).unwrap();
        assert_eq!(rep.fields_unlinked, 3);
        assert!(!unlinked.contains("ADDIN EN.CITE"));

        let idx2 = DocumentIndex::parse(&unlinked).unwrap();
        assert_eq!(idx2.fields.len(), 0);
        assert_eq!(idx2.paragraphs[0].plain_text, "See (NoSep, 2022).");
        assert!(unlinked.contains(r#"<w:vertAlign w:val="superscript"/>"#));
        assert_eq!(idx2.paragraphs[1].plain_text, "Ref 1.");
        assert_eq!(idx2.paragraphs[2].plain_text, "Empty end.");
    }

    #[test]
    fn unlink_preserves_interleaved_comments_and_non_zotero_bookmarks_in_head_and_full_spans() {
        let doc = wrap_doc(concat!(
            "<w:body><w:p>",
            // 1. Separated field with commentRangeStart/End/Reference and non-Zotero bookmark inside instr region
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:commentRangeStart w:id="7"/>"#,
            r#"<w:bookmarkStart w:id="1" w:name="_RefInstr"/>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1"} </w:instrText></w:r>"#,
            r#"<w:bookmarkEnd w:id="1"/>"#,
            r#"<w:commentRangeEnd w:id="7"/>"#,
            r#"<w:r><w:rPr><w:rStyle w:val="CommentReference"/></w:rPr><w:commentReference w:id="7"/></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>[1]</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            // 2. Unseparated field (no separate) with comment anchor + non-Zotero bookmark + ZOTERO_BREF
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:commentRangeStart w:id="8"/>"#,
            r#"<w:bookmarkStart w:id="2" w:name="KeepAnchor"/>"#,
            r#"<w:bookmarkStart w:id="3" w:name="ZOTERO_BREF_dead"/>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c2"} </w:instrText></w:r>"#,
            r#"<w:bookmarkEnd w:id="3"/>"#,
            r#"<w:bookmarkEnd w:id="2"/>"#,
            r#"<w:commentRangeEnd w:id="8"/>"#,
            r#"<w:r><w:commentReference w:id="8"/></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            // 3. Unseparated EndNote field recovering DisplayText with interleaved comment anchor
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:commentRangeStart w:id="9"/>"#,
            r#"<w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Lee&lt;/Author&gt;&lt;Year&gt;2025&lt;/Year&gt;&lt;DisplayText&gt;2&lt;/DisplayText&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r>"#,
            r#"<w:commentRangeEnd w:id="9"/>"#,
            r#"<w:r><w:commentReference w:id="9"/></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            "</w:p></w:body>",
        ));
        let idx = DocumentIndex::parse(&doc).unwrap();
        let (unlinked, rep) = unlink_citations_full(&doc, &idx, UnlinkScope::All).unwrap();
        assert_eq!(rep.fields_unlinked, 3);
        assert_eq!(rep.bookmarks_unlinked, 1);

        assert!(unlinked.contains(r#"<w:commentRangeStart w:id="7"/>"#));
        assert!(unlinked.contains(r#"<w:commentRangeEnd w:id="7"/>"#));
        assert!(unlinked.contains(r#"<w:commentReference w:id="7"/>"#));
        assert!(unlinked.contains(r#"<w:bookmarkStart w:id="1" w:name="_RefInstr"/>"#));
        assert!(unlinked.contains(r#"<w:bookmarkEnd w:id="1"/>"#));

        assert!(unlinked.contains(r#"<w:commentRangeStart w:id="8"/>"#));
        assert!(unlinked.contains(r#"<w:commentRangeEnd w:id="8"/>"#));
        assert!(unlinked.contains(r#"<w:commentReference w:id="8"/>"#));
        assert!(unlinked.contains(r#"<w:bookmarkStart w:id="2" w:name="KeepAnchor"/>"#));
        assert!(unlinked.contains(r#"<w:bookmarkEnd w:id="2"/>"#));
        assert!(!unlinked.contains("ZOTERO_BREF_dead"));

        assert!(unlinked.contains(r#"<w:commentRangeStart w:id="9"/>"#));
        assert!(unlinked.contains(r#"<w:commentRangeEnd w:id="9"/>"#));
        assert!(unlinked.contains(r#"<w:commentReference w:id="9"/>"#));

        let idx2 = DocumentIndex::parse(&unlinked).unwrap();
        assert_eq!(idx2.fields.len(), 0);
        assert_eq!(idx2.paragraphs[0].plain_text, "[1]2");
    }

    #[test]
    fn unlink_removes_del_instr_text_and_prunes_emptied_revision_wrappers() {
        let doc = wrap_doc(concat!(
            "<w:body>",
            // 1. <w:del><w:r><w:delInstrText>...</w:delInstrText></w:r></w:del> + <w:ins><w:r><w:instrText>...</w:instrText></w:r></w:ins>
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:del w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:delInstrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"old":true} </w:delInstrText></w:r></w:del>"#,
            r#"<w:ins w:id="2" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1","citationItems":[]} </w:instrText></w:r></w:ins>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>[1]</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            // 2. Nested <w:ins><w:del><w:delInstrText/></w:del></w:ins> + kept <w:delText> & comment marker inside wrappers
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:ins w:id="3" w:author="A"><w:del w:id="4" w:author="A"><w:r><w:delInstrText> ADDIN ZOTERO_ITEM CSL_CITATION {"nested":true} </w:delInstrText></w:r></w:del></w:ins>"#,
            r#"<w:del w:id="5" w:author="A"><w:r><w:delInstrText> OLD </w:delInstrText></w:r><w:r><w:delText>keep-del</w:delText></w:r></w:del>"#,
            r#"<w:ins w:id="6" w:author="A"><w:commentRangeStart w:id="10"/><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c2","citationItems":[]} </w:instrText></w:r><w:commentRangeEnd w:id="10"/></w:ins>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>[2]</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            // 3. Revision wrapper opening inside instruction region and closing after separate (must stay balanced)
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:ins w:id="7" w:author="A"><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c3","citationItems":[]} </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>[3]</w:t></w:r></w:ins><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            "</w:body>",
        ));
        let idx = DocumentIndex::parse(&doc).unwrap();
        let (unlinked, rep) = unlink_citations(&doc, &idx, UnlinkScope::Zotero).unwrap();
        assert_eq!(rep.fields_unlinked, 3);
        wordx_span::verify_well_formed_xml(&unlinked).unwrap();
        assert!(!unlinked.contains("delInstrText"));
        assert!(!unlinked.contains("instrText"));
        assert!(!unlinked.contains(r#"w:id="1""#));
        assert!(!unlinked.contains(r#"w:id="2""#));
        assert!(!unlinked.contains(r#"w:id="3""#));
        assert!(!unlinked.contains(r#"w:id="4""#));
        assert!(unlinked.contains(
            r#"<w:del w:id="5" w:author="A"><w:r><w:delText>keep-del</w:delText></w:r></w:del>"#
        ));
        assert!(unlinked.contains(r#"<w:ins w:id="6" w:author="A"><w:commentRangeStart w:id="10"/><w:commentRangeEnd w:id="10"/></w:ins>"#));
        assert!(
            unlinked.contains(r#"<w:ins w:id="7" w:author="A"><w:r><w:t>[3]</w:t></w:r></w:ins>"#)
        );

        let idx2 = DocumentIndex::parse(&unlinked).unwrap();
        assert_eq!(idx2.fields.len(), 0);
        assert_eq!(idx2.paragraphs[0].plain_text, "[1]");
        assert_eq!(idx2.paragraphs[1].plain_text, "[2]");
        assert_eq!(idx2.paragraphs[2].plain_text, "[3]");
    }
}
