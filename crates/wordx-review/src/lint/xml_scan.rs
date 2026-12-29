use std::collections::{BTreeMap, BTreeSet, HashMap};

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use wordx_cite::{ScannedSupParagraph, SuperscriptXmlScanner};
use wordx_span::DocumentIndex;

use super::fonts::{
    CjkLayoutStats, FontAccum, MojibakeAccum, commit_rfonts_slots, detect_mojibake_font,
    extract_rfonts_slots, is_cjk_char,
};
use super::rules::{
    has_truthy_dirty_attr, is_non_100_width_scale, is_nonzero_char_spacing, parse_xml_on_off,
};
use super::styles_cache::StylesLintCache;
use super::{LintIssue, LintProfile, LintSeverity, record_doc_xml_scan, record_styles_xml_scan};

#[derive(Default, Clone, Copy)]
pub(super) struct InlineParaPagination {
    pub(super) outline_lvl: Option<u8>,
    pub(super) keep_next: Option<bool>,
    pub(super) widow_control: Option<bool>,
}

#[derive(Default)]
pub(super) struct ScannedParaFmt {
    pub(super) inline_snap_to_grid: Option<bool>,
    pub(super) inline_outline_lvl: Option<u8>,
    pub(super) inline_num_id: Option<u64>,
    pub(super) inline_ilvl: Option<u8>,
    pub(super) in_zotero_bibl_field: bool,
    pub(super) runs: Vec<ScannedRunFmt>,
}

#[derive(Default)]
pub(super) struct ScannedRunFmt {
    pub(super) text: String,
    pub(super) caps: Option<bool>,
    pub(super) bold: Option<bool>,
    pub(super) font_ascii: Option<String>,
    pub(super) font_east_asia: Option<String>,
    pub(super) size_half_pt: Option<u32>,
    pub(super) color: Option<String>,
    pub(super) char_spacing: Option<String>,
    pub(super) width_scale: Option<String>,
}

#[derive(Default)]
struct PendingTcFitScan {
    tc_pr_depth: usize,
    tc_pr_change_depth: usize,
    has_tc_fit_text: bool,
    first_cjk_para_idx: Option<usize>,
    first_cjk_snippet: String,
}

#[derive(Default)]
struct PendingTableScan {
    tbl_style: Option<String>,
    tbl_borders_present: bool,
    any_real_border: bool,
    para_count: usize,
    first_para_idx: Option<usize>,
}

struct PendingRunScan {
    para_idx: Option<usize>,
    has_east_asia: bool,
    has_visible_content: bool,
    rfonts_entries: Vec<Vec<(&'static str, String)>>,
}

fn active_run_mut<'a>(
    run_stack: &'a mut [PendingRunScan],
    p_stack: &[usize],
    ppr_depth: usize,
    math_depth: usize,
) -> Option<&'a mut PendingRunScan> {
    if ppr_depth > 0 || math_depth > 0 {
        return None;
    }
    let cur_para = p_stack.last().copied();
    run_stack.last_mut().filter(|r| r.para_idx == cur_para)
}

#[allow(clippy::too_many_arguments)]
fn handle_wt_text(
    t: &str,
    check_spacing: bool,
    has_preserve: bool,
    is_doc: bool,
    ppr_depth: usize,
    math_depth: usize,
    del_depth: usize,
    in_run: bool,
    run_has_east_asia: bool,
    p_stack: &[usize],
    issues: &mut Vec<LintIssue>,
    cjk: Option<&mut CjkLayoutStats>,
) {
    let is_xml_ws = |c: char| matches!(c, ' ' | '\t' | '\r' | '\n');
    if check_spacing && !has_preserve && (t.starts_with(is_xml_ws) || t.ends_with(is_xml_ws)) {
        issues.push(LintIssue {
            code: "W001".to_string(),
            severity: LintSeverity::Warning,
            para_idx: p_stack.last().copied(),
            message: "<w:t> has boundary whitespace without xml:space=\"preserve\"".to_string(),
            snippet: t.chars().take(60).collect(),
        });
    }
    if is_doc
        && ppr_depth == 0
        && math_depth == 0
        && del_depth == 0
        && let Some(st) = cjk
    {
        let n_cjk = t.chars().filter(|&c| is_cjk_char(c)).count();
        if n_cjk > 0 {
            st.total_cjk_chars += n_cjk;
            if in_run && !run_has_east_asia {
                st.cjk_runs_missing_east_asia += 1;
                if st.first_missing_snippet.is_empty() {
                    st.first_missing_para = p_stack.last().copied();
                    st.first_missing_snippet = t.chars().take(60).collect();
                }
            }
        }
    }
}

/// Shared streaming scanner for W001 run-boundary spacing, `w:rFonts` drift/table/mojibake
/// tracking, and CJK `docGrid`/`eastAsia` layout statistics.
pub(super) struct SpacingAndRfontsScanner {
    is_doc: bool,
    check_spacing: bool,
    track_used_and_mojibake: bool,
    track_cjk: bool,
    pub(super) w001_issues: Vec<LintIssue>,
    pub(super) font_acc: BTreeMap<String, FontAccum>,
    pub(super) used_rfonts: BTreeSet<String>,
    pub(super) mojibake: BTreeMap<String, MojibakeAccum>,
    pub(super) cjk_stats: CjkLayoutStats,
    p_stack: Vec<usize>,
    next_para_idx: usize,
    fallback_depth: usize,
    ppr_depth: usize,
    math_depth: usize,
    del_depth: usize,
    pr_change_depth: usize,
    sect_pr_change_depth: usize,
    run_stack: Vec<PendingRunScan>,
    in_wt: bool,
    has_preserve: bool,
    wt_buf: String,
    in_del_text: bool,
    del_text_buf: String,
}

impl SpacingAndRfontsScanner {
    pub(super) fn new(
        is_doc: bool,
        check_spacing: bool,
        track_used_and_mojibake: bool,
        track_cjk: bool,
    ) -> Self {
        Self {
            is_doc,
            check_spacing,
            track_used_and_mojibake,
            track_cjk,
            w001_issues: Vec::new(),
            font_acc: BTreeMap::new(),
            used_rfonts: BTreeSet::new(),
            mojibake: BTreeMap::new(),
            cjk_stats: CjkLayoutStats::default(),
            p_stack: Vec::new(),
            next_para_idx: 0,
            fallback_depth: 0,
            ppr_depth: 0,
            math_depth: 0,
            del_depth: 0,
            pr_change_depth: 0,
            sect_pr_change_depth: 0,
            run_stack: Vec::new(),
            in_wt: false,
            has_preserve: false,
            wt_buf: String::new(),
            in_del_text: false,
            del_text_buf: String::new(),
        }
    }

    fn record_rfonts(&mut self, e: &BytesStart<'_>, is_w_rfonts: bool) {
        let slots = extract_rfonts_slots(e);
        if slots.is_empty() {
            return;
        }
        let para_idx = if self.is_doc {
            self.p_stack.last().copied()
        } else {
            None
        };
        if self.track_used_and_mojibake {
            for (slot_name, val) in &slots {
                self.used_rfonts.insert(val.clone());
                if is_w_rfonts && let Some(suggested) = detect_mojibake_font(val) {
                    let entry = self
                        .mojibake
                        .entry(val.clone())
                        .or_insert_with(|| MojibakeAccum {
                            suggested,
                            occurrences: 0,
                            first_para_idx: para_idx,
                            first_snippet: format!(r#"w:{slot_name}="{val}""#),
                        });
                    entry.occurrences += 1;
                }
            }
        }
        if is_w_rfonts {
            let in_body_run_scope = self.ppr_depth == 0 && self.math_depth == 0;
            if self.is_doc
                && in_body_run_scope
                && let Some(cur_run) = self
                    .run_stack
                    .last_mut()
                    .filter(|r| r.para_idx == self.p_stack.last().copied())
            {
                if slots.iter().any(|(slot, _)| *slot == "eastAsia") {
                    cur_run.has_east_asia = true;
                }
                cur_run.rfonts_entries.push(slots);
            } else {
                commit_rfonts_slots(slots, para_idx, &mut self.font_acc);
            }
        }
    }

    pub(super) fn on_event(&mut self, ev: &Event<'_>) {
        match ev {
            Event::Start(e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    self.fallback_depth += 1;
                    return;
                }
                if self.fallback_depth > 0 {
                    return;
                }
                let ln = qname.rsplit_once(':').map_or(qname, |(_, tail)| tail);
                if ln == "rFonts" && self.pr_change_depth == 0 {
                    self.record_rfonts(e, qname == "w:rFonts");
                }
                match qname {
                    "w:pPrChange" | "w:rPrChange" => self.pr_change_depth += 1,
                    "w:sectPrChange" => self.sect_pr_change_depth += 1,
                    "w:p" if self.is_doc => {
                        self.p_stack.push(self.next_para_idx);
                        self.next_para_idx += 1;
                    }
                    "w:pPr" if !self.p_stack.is_empty() && self.pr_change_depth == 0 => {
                        self.ppr_depth += 1;
                    }
                    "m:oMath" | "m:oMathPara" => self.math_depth += 1,
                    "w:del" | "w:moveFrom" if self.ppr_depth == 0 => self.del_depth += 1,
                    "w:r" if self.is_doc && self.ppr_depth == 0 && self.math_depth == 0 => {
                        self.run_stack.push(PendingRunScan {
                            para_idx: self.p_stack.last().copied(),
                            has_east_asia: false,
                            has_visible_content: false,
                            rfonts_entries: Vec::new(),
                        });
                    }
                    "w:docGrid" if self.track_cjk && self.sect_pr_change_depth == 0 => {
                        self.cjk_stats.has_doc_grid = true;
                    }
                    "w:t" if self.check_spacing || self.is_doc => {
                        self.in_wt = true;
                        self.wt_buf.clear();
                        self.has_preserve = self.check_spacing
                            && e.attributes().flatten().any(|a| {
                                a.key.as_ref() == "xml:space" && a.value.as_ref() == "preserve"
                            });
                    }
                    "w:delText" if self.is_doc && !self.run_stack.is_empty() => {
                        self.in_del_text = true;
                        self.del_text_buf.clear();
                    }
                    "w:sym"
                    | "w:noBreakHyphen"
                    | "w:footnoteReference"
                    | "w:endnoteReference"
                    | "w:pgNum"
                    | "w:ruby"
                        if self.is_doc =>
                    {
                        if let Some(cur_run) = active_run_mut(
                            &mut self.run_stack,
                            &self.p_stack,
                            self.ppr_depth,
                            self.math_depth,
                        ) {
                            cur_run.has_visible_content = true;
                        }
                    }
                    _ => {}
                }
            }
            Event::Empty(e) => {
                if self.fallback_depth > 0 {
                    return;
                }
                let qn = e.name();
                let qname = qn.as_ref();
                let ln = qname.rsplit_once(':').map_or(qname, |(_, tail)| tail);
                if ln == "rFonts" && self.pr_change_depth == 0 {
                    self.record_rfonts(e, qname == "w:rFonts");
                }
                match qname {
                    "w:p" if self.is_doc => self.next_para_idx += 1,
                    "w:docGrid" if self.track_cjk && self.sect_pr_change_depth == 0 => {
                        self.cjk_stats.has_doc_grid = true;
                    }
                    "w:sym"
                    | "w:noBreakHyphen"
                    | "w:footnoteReference"
                    | "w:endnoteReference"
                    | "w:pgNum"
                        if self.is_doc =>
                    {
                        if let Some(cur_run) = active_run_mut(
                            &mut self.run_stack,
                            &self.p_stack,
                            self.ppr_depth,
                            self.math_depth,
                        ) {
                            cur_run.has_visible_content = true;
                        }
                    }
                    _ => {}
                }
            }
            Event::Text(e) if self.fallback_depth == 0 => {
                if self.in_wt {
                    self.wt_buf.push_str(&e.xml10_content());
                } else if self.in_del_text {
                    self.del_text_buf.push_str(&e.xml10_content());
                }
            }
            Event::GeneralRef(e) if self.fallback_depth == 0 => {
                if (self.in_wt || self.in_del_text)
                    && let Ok(t) = wordx_span::decode_general_ref(e)
                {
                    if self.in_wt {
                        self.wt_buf.push_str(&t);
                    } else if self.in_del_text {
                        self.del_text_buf.push_str(&t);
                    }
                }
            }
            Event::End(e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    self.fallback_depth = self.fallback_depth.saturating_sub(1);
                    return;
                }
                if self.fallback_depth > 0 {
                    return;
                }
                match qname {
                    "w:t" => {
                        if self.in_wt && !self.wt_buf.is_empty() {
                            if self.is_doc
                                && !self.wt_buf.trim().is_empty()
                                && let Some(cur_run) = active_run_mut(
                                    &mut self.run_stack,
                                    &self.p_stack,
                                    self.ppr_depth,
                                    self.math_depth,
                                )
                            {
                                cur_run.has_visible_content = true;
                            }
                            let active = active_run_mut(
                                &mut self.run_stack,
                                &self.p_stack,
                                self.ppr_depth,
                                self.math_depth,
                            );
                            let in_active_run = active.is_some() && self.del_depth == 0;
                            let run_has_east_asia = active.is_some_and(|r| r.has_east_asia);
                            let cjk_ref = self.track_cjk.then_some(&mut self.cjk_stats);
                            handle_wt_text(
                                &self.wt_buf,
                                self.check_spacing,
                                self.has_preserve,
                                self.is_doc,
                                self.ppr_depth,
                                self.math_depth,
                                self.del_depth,
                                in_active_run,
                                run_has_east_asia,
                                &self.p_stack,
                                &mut self.w001_issues,
                                cjk_ref,
                            );
                        }
                        self.in_wt = false;
                        self.wt_buf.clear();
                        self.has_preserve = false;
                    }
                    "w:delText" => {
                        if self.in_del_text
                            && !self.del_text_buf.trim().is_empty()
                            && let Some(cur_run) = active_run_mut(
                                &mut self.run_stack,
                                &self.p_stack,
                                self.ppr_depth,
                                self.math_depth,
                            )
                        {
                            cur_run.has_visible_content = true;
                        }
                        self.in_del_text = false;
                        self.del_text_buf.clear();
                    }
                    "w:r" if self.is_doc && self.ppr_depth == 0 && self.math_depth == 0 => {
                        if let Some(finished) = self.run_stack.pop()
                            && finished.has_visible_content
                        {
                            for slots in finished.rfonts_entries {
                                commit_rfonts_slots(slots, finished.para_idx, &mut self.font_acc);
                            }
                        }
                    }
                    "w:pPrChange" | "w:rPrChange" => {
                        self.pr_change_depth = self.pr_change_depth.saturating_sub(1);
                    }
                    "w:sectPrChange" => {
                        self.sect_pr_change_depth = self.sect_pr_change_depth.saturating_sub(1);
                    }
                    "w:pPr" if !self.p_stack.is_empty() && self.pr_change_depth == 0 => {
                        self.ppr_depth = self.ppr_depth.saturating_sub(1);
                    }
                    "m:oMath" | "m:oMathPara" => {
                        self.math_depth = self.math_depth.saturating_sub(1);
                    }
                    "w:del" | "w:moveFrom" if self.ppr_depth == 0 => {
                        self.del_depth = self.del_depth.saturating_sub(1);
                    }
                    "w:p" if self.is_doc => {
                        self.p_stack.pop();
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

pub(super) fn scan_rfonts(xml: &str, is_doc: bool, acc: &mut BTreeMap<String, FontAccum>) {
    if is_doc {
        record_doc_xml_scan();
    } else {
        record_styles_xml_scan();
    }
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut scanner = SpacingAndRfontsScanner::new(is_doc, false, false, false);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(ev) => scanner.on_event(&ev),
        }
    }
    *acc = super::fonts::merge_font_acc(acc, &scanner.font_acc);
}

/// Shared streaming scanner for nested `<w:sdt>` inside `<w:sdtContent>` and
/// `<w:footnotePr>` / `<w:endnotePr>` presence.
#[derive(Default)]
pub(super) struct NestedSdtAndNotePrScanner {
    pub(super) nested_sdts: Vec<(Option<usize>, String)>,
    pub(super) has_footnote_pr: bool,
    pub(super) has_endnote_pr: bool,
    fallback_depth: usize,
    sdt_content_depth: usize,
    p_stack: Vec<usize>,
    next_para_idx: usize,
}

impl NestedSdtAndNotePrScanner {
    pub(super) fn on_event(&mut self, ev: &Event<'_>) {
        match ev {
            Event::Start(e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    self.fallback_depth += 1;
                    return;
                }
                if self.fallback_depth > 0 {
                    return;
                }
                match qname {
                    "w:p" => {
                        self.p_stack.push(self.next_para_idx);
                        self.next_para_idx += 1;
                    }
                    "w:sdt" if self.sdt_content_depth > 0 => {
                        self.nested_sdts.push((
                            self.p_stack.last().copied(),
                            "<w:sdt> nested inside <w:sdtContent>".to_string(),
                        ));
                    }
                    "w:sdtContent" => self.sdt_content_depth += 1,
                    "w:footnotePr" => self.has_footnote_pr = true,
                    "w:endnotePr" => self.has_endnote_pr = true,
                    _ => {}
                }
            }
            Event::Empty(e) if self.fallback_depth == 0 => match e.name().as_ref() {
                "w:p" => self.next_para_idx += 1,
                "w:sdt" if self.sdt_content_depth > 0 => {
                    self.nested_sdts.push((
                        self.p_stack.last().copied(),
                        "<w:sdt/> nested inside <w:sdtContent>".to_string(),
                    ));
                }
                "w:footnotePr" => self.has_footnote_pr = true,
                "w:endnotePr" => self.has_endnote_pr = true,
                _ => {}
            },
            Event::End(e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    self.fallback_depth = self.fallback_depth.saturating_sub(1);
                } else if self.fallback_depth == 0 {
                    match qname {
                        "w:p" => {
                            self.p_stack.pop();
                        }
                        "w:sdtContent" => {
                            self.sdt_content_depth = self.sdt_content_depth.saturating_sub(1);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

pub(super) fn find_nested_sdts_in_xml(xml: &str) -> Vec<(Option<usize>, String)> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut scanner = NestedSdtAndNotePrScanner::default();
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(ev) => scanner.on_event(&ev),
        }
    }
    scanner.nested_sdts
}

pub(super) fn scan_note_pr_presence(xml: &str) -> (bool, bool) {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut scanner = NestedSdtAndNotePrScanner::default();
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(ev) => {
                scanner.on_event(&ev);
                if scanner.has_footnote_pr && scanner.has_endnote_pr {
                    break;
                }
            }
        }
    }
    (scanner.has_footnote_pr, scanner.has_endnote_pr)
}

/// Streaming scanner for per-paragraph `<w:pPr>` pagination overrides
/// (`outlineLvl`, `keepNext`, `widowControl`).
pub(super) struct InlineParaPaginationScanner {
    pub(super) paragraphs: Vec<InlineParaPagination>,
    fallback_depth: usize,
    p_stack: Vec<usize>,
    next_para_idx: usize,
    ppr_depth: usize,
    pr_change_depth: usize,
}

impl InlineParaPaginationScanner {
    pub(super) fn with_capacity(cap: usize) -> Self {
        Self {
            paragraphs: Vec::with_capacity(cap),
            fallback_depth: 0,
            p_stack: Vec::new(),
            next_para_idx: 0,
            ppr_depth: 0,
            pr_change_depth: 0,
        }
    }

    fn apply_prop(&mut self, e: &BytesStart<'_>) {
        if self.ppr_depth != 1 || self.pr_change_depth > 0 {
            return;
        }
        let Some(&p_idx) = self.p_stack.last() else {
            return;
        };
        let Some(inline) = self.paragraphs.get_mut(p_idx) else {
            return;
        };
        match e.name().as_ref() {
            "w:keepNext" => inline.keep_next = Some(wordx_span::parse_on_off_raw(e)),
            "w:widowControl" => inline.widow_control = Some(wordx_span::parse_on_off_raw(e)),
            "w:outlineLvl" => {
                if let Some(lvl) = wordx_span::attr_value_lossy(e, "w:val")
                    .and_then(|s| s.trim().parse::<u8>().ok())
                {
                    inline.outline_lvl = Some(lvl);
                }
            }
            _ => {}
        }
    }

    pub(super) fn on_event(&mut self, ev: &Event<'_>) {
        match ev {
            Event::Start(e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    self.fallback_depth += 1;
                    return;
                }
                if self.fallback_depth > 0 {
                    return;
                }
                match qname {
                    "w:pPrChange" | "w:rPrChange" => self.pr_change_depth += 1,
                    "w:p" => {
                        let idx = self.next_para_idx;
                        self.next_para_idx += 1;
                        self.p_stack.push(idx);
                        self.paragraphs.push(InlineParaPagination::default());
                    }
                    "w:pPr" if !self.p_stack.is_empty() && self.pr_change_depth == 0 => {
                        self.ppr_depth += 1;
                    }
                    "w:keepNext" | "w:widowControl" | "w:outlineLvl" => self.apply_prop(e),
                    _ => {}
                }
            }
            Event::Empty(e) if self.fallback_depth == 0 => match e.name().as_ref() {
                "w:p" => {
                    self.next_para_idx += 1;
                    self.paragraphs.push(InlineParaPagination::default());
                }
                "w:keepNext" | "w:widowControl" | "w:outlineLvl" => self.apply_prop(e),
                _ => {}
            },
            Event::End(e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    self.fallback_depth = self.fallback_depth.saturating_sub(1);
                } else if self.fallback_depth == 0 {
                    match qname {
                        "w:pPrChange" | "w:rPrChange" => {
                            self.pr_change_depth = self.pr_change_depth.saturating_sub(1);
                        }
                        "w:pPr" if !self.p_stack.is_empty() && self.pr_change_depth == 0 => {
                            self.ppr_depth = self.ppr_depth.saturating_sub(1);
                        }
                        "w:p" => {
                            self.p_stack.pop();
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

/// Streaming scanner for dirty fields (`w:dirty="true"` / `w:dirty="1"`) on
/// `<w:fldChar>` and `<w:fldSimple>`.
#[derive(Default)]
pub(super) struct DirtyFieldScanner {
    pub(super) dirty_field_count: usize,
    pub(super) first_dirty_para: Option<usize>,
    pub(super) first_dirty_snippet: String,
    fallback_depth: usize,
    p_stack: Vec<usize>,
    next_para_idx: usize,
}

impl DirtyFieldScanner {
    fn check_dirty(&mut self, e: &BytesStart<'_>, xml: &str, ev_start: usize, ev_end: usize) {
        if has_truthy_dirty_attr(e) {
            if self.dirty_field_count == 0 {
                self.first_dirty_para = self.p_stack.last().copied();
                self.first_dirty_snippet = xml[ev_start..ev_end].chars().take(120).collect();
            }
            self.dirty_field_count += 1;
        }
    }

    pub(super) fn on_event(&mut self, ev: &Event<'_>, xml: &str, ev_start: usize, ev_end: usize) {
        match ev {
            Event::Start(e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    self.fallback_depth += 1;
                    return;
                }
                if self.fallback_depth > 0 {
                    return;
                }
                match qname {
                    "w:p" => {
                        self.p_stack.push(self.next_para_idx);
                        self.next_para_idx += 1;
                    }
                    "w:fldChar" | "w:fldSimple" => self.check_dirty(e, xml, ev_start, ev_end),
                    _ => {}
                }
            }
            Event::Empty(e) if self.fallback_depth == 0 => match e.name().as_ref() {
                "w:p" => self.next_para_idx += 1,
                "w:fldChar" | "w:fldSimple" => self.check_dirty(e, xml, ev_start, ev_end),
                _ => {}
            },
            Event::End(e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    self.fallback_depth = self.fallback_depth.saturating_sub(1);
                } else if self.fallback_depth == 0 && qname == "w:p" {
                    self.p_stack.pop();
                }
            }
            _ => {}
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn apply_scan_leaf_props(
    e: &BytesStart<'_>,
    ppr_depth: usize,
    ppr_change_depth: usize,
    numpr_depth: usize,
    in_run_rpr: bool,
    rpr_change_depth: usize,
    p_stack: &[usize],
    para_scans: &mut HashMap<usize, ScannedParaFmt>,
    cur_run: &mut Option<ScannedRunFmt>,
) {
    match e.name().as_ref() {
        "w:snapToGrid" if ppr_depth == 1 && ppr_change_depth == 0 => {
            if let Some(&p_idx) = p_stack.last()
                && let Some(info) = para_scans.get_mut(&p_idx)
            {
                info.inline_snap_to_grid = Some(parse_xml_on_off(e));
            }
        }
        "w:outlineLvl" if ppr_depth == 1 && ppr_change_depth == 0 => {
            if let (Some(&p_idx), Some(lvl)) = (
                p_stack.last(),
                wordx_span::attr_value_lossy(e, "w:val").and_then(|v| v.trim().parse::<u8>().ok()),
            ) && let Some(info) = para_scans.get_mut(&p_idx)
            {
                info.inline_outline_lvl = Some(lvl);
            }
        }
        "w:numId" if ppr_depth == 1 && ppr_change_depth == 0 && numpr_depth > 0 => {
            if let (Some(&p_idx), Some(nid)) = (
                p_stack.last(),
                wordx_span::attr_value_lossy(e, "w:val").and_then(|v| v.trim().parse::<u64>().ok()),
            ) && let Some(info) = para_scans.get_mut(&p_idx)
            {
                info.inline_num_id = Some(nid);
            }
        }
        "w:ilvl" if ppr_depth == 1 && ppr_change_depth == 0 && numpr_depth > 0 => {
            if let (Some(&p_idx), Some(ilvl)) = (
                p_stack.last(),
                wordx_span::attr_value_lossy(e, "w:val").and_then(|v| v.trim().parse::<u8>().ok()),
            ) && let Some(info) = para_scans.get_mut(&p_idx)
            {
                info.inline_ilvl = Some(ilvl);
            }
        }
        "w:caps" if in_run_rpr && rpr_change_depth == 0 => {
            if let Some(r) = cur_run.as_mut() {
                r.caps = Some(parse_xml_on_off(e));
            }
        }
        "w:b" if in_run_rpr && rpr_change_depth == 0 => {
            if let Some(r) = cur_run.as_mut() {
                r.bold = Some(parse_xml_on_off(e));
            }
        }
        "w:rFonts" if in_run_rpr && rpr_change_depth == 0 => {
            if let Some(r) = cur_run.as_mut() {
                if let Some(f) = wordx_span::attr_value_lossy(e, "w:ascii")
                    .or_else(|| wordx_span::attr_value_lossy(e, "w:hAnsi"))
                {
                    let t = f.trim();
                    if !t.is_empty() {
                        r.font_ascii = Some(t.to_string());
                    }
                }
                if let Some(ea) = wordx_span::attr_value_lossy(e, "w:eastAsia") {
                    let t = ea.trim();
                    if !t.is_empty() {
                        r.font_east_asia = Some(t.to_string());
                    }
                }
            }
        }
        "w:sz" if in_run_rpr && rpr_change_depth == 0 => {
            if let Some(r) = cur_run.as_mut() {
                r.size_half_pt = wordx_span::attr_value_lossy(e, "w:val")
                    .and_then(|v| v.trim().parse::<u32>().ok());
            }
        }
        "w:color" if in_run_rpr && rpr_change_depth == 0 => {
            if let Some(r) = cur_run.as_mut()
                && let Some(c) = wordx_span::attr_value_lossy(e, "w:val")
            {
                let t = c.trim();
                if !t.is_empty() && !t.eq_ignore_ascii_case("auto") {
                    r.color = Some(t.trim_start_matches('#').to_ascii_uppercase());
                }
            }
        }
        "w:spacing" if in_run_rpr && rpr_change_depth == 0 => {
            if let Some(v) = wordx_span::attr_value_lossy(e, "w:val")
                && is_nonzero_char_spacing(&v)
                && let Some(r) = cur_run.as_mut()
            {
                r.char_spacing = Some(v.trim().to_string());
            }
        }
        "w:w" if in_run_rpr && rpr_change_depth == 0 => {
            if let Some(v) = wordx_span::attr_value_lossy(e, "w:val")
                && is_non_100_width_scale(&v)
                && let Some(r) = cur_run.as_mut()
            {
                r.width_scale = Some(v.trim().to_string());
            }
        }
        _ => {}
    }
}

/// Streaming scanner for academic format, numbering, line-number, and table `tcFitText` rules.
struct FormatLayoutScanner<'a> {
    bordered_tbl_styles: &'a BTreeSet<String>,
    para_scans: HashMap<usize, ScannedParaFmt>,
    any_active_line_pitch: bool,
    linenum_issues: Vec<LintIssue>,
    fit_text_issues: Vec<LintIssue>,
    fallback_depth: usize,
    p_stack: Vec<usize>,
    next_para_idx: usize,
    ppr_depth: usize,
    ppr_change_depth: usize,
    rpr_change_depth: usize,
    sect_pr_change_depth: usize,
    math_depth: usize,
    del_depth: usize,
    numpr_depth: usize,
    fmt_sect_depth: usize,
    cur_sect_has_linenum: bool,
    pending_borderless_tables: Vec<(Option<usize>, String)>,
    pending_neg_anchors: Vec<(Option<usize>, i64, &'static str)>,
    tbl_stack: Vec<PendingTableScan>,
    tc_stack: Vec<PendingTcFitScan>,
    tbl_pr_depth: usize,
    tbl_borders_depth: usize,
    anchor_depth: usize,
    cur_anchor_axis: &'static str,
    in_pos_offset: bool,
    pos_offset_buf: String,
    fmt_cur_run: Option<ScannedRunFmt>,
    fmt_run_depth: usize,
    fmt_in_run_rpr: bool,
    fmt_in_wt: bool,
    in_instr: bool,
    instr_buf: String,
    fld_stack: Vec<bool>,
    fld_wait_instr: Vec<bool>,
}

impl<'a> FormatLayoutScanner<'a> {
    fn new(para_cap: usize, bordered_tbl_styles: &'a BTreeSet<String>) -> Self {
        Self {
            bordered_tbl_styles,
            para_scans: HashMap::with_capacity(para_cap),
            any_active_line_pitch: false,
            linenum_issues: Vec::new(),
            fit_text_issues: Vec::new(),
            fallback_depth: 0,
            p_stack: Vec::new(),
            next_para_idx: 0,
            ppr_depth: 0,
            ppr_change_depth: 0,
            rpr_change_depth: 0,
            sect_pr_change_depth: 0,
            math_depth: 0,
            del_depth: 0,
            numpr_depth: 0,
            fmt_sect_depth: 0,
            cur_sect_has_linenum: false,
            pending_borderless_tables: Vec::new(),
            pending_neg_anchors: Vec::new(),
            tbl_stack: Vec::new(),
            tc_stack: Vec::new(),
            tbl_pr_depth: 0,
            tbl_borders_depth: 0,
            anchor_depth: 0,
            cur_anchor_axis: "H",
            in_pos_offset: false,
            pos_offset_buf: String::new(),
            fmt_cur_run: None,
            fmt_run_depth: 0,
            fmt_in_run_rpr: false,
            fmt_in_wt: false,
            in_instr: false,
            instr_buf: String::new(),
            fld_stack: Vec::new(),
            fld_wait_instr: Vec::new(),
        }
    }

    fn is_grid_style(&self, st: &str) -> bool {
        let low = st.trim().to_ascii_lowercase();
        self.bordered_tbl_styles.contains(&low) || low.contains("grid") || low.contains("网格")
    }

    fn flush_section(&mut self) {
        if self.cur_sect_has_linenum {
            for (p_idx, desc) in self.pending_borderless_tables.drain(..) {
                self.linenum_issues.push(LintIssue {
                    code: "LAY_LINENUM_SUPPRESSED".to_string(),
                    severity: LintSeverity::Warning,
                    para_idx: p_idx,
                    message: format!(
                        "active <w:lnNumType> with multi-paragraph {desc} may suppress or desynchronize margin line numbers"
                    ),
                    snippet: desc,
                });
            }
            for (p_idx, offset, axis) in self.pending_neg_anchors.drain(..) {
                self.linenum_issues.push(LintIssue {
                    code: "LAY_LINENUM_SUPPRESSED".to_string(),
                    severity: LintSeverity::Warning,
                    para_idx: p_idx,
                    message: format!(
                        "active <w:lnNumType> with floating <wp:anchor> negative {axis} offset (<wp:posOffset>{offset}</wp:posOffset>) encroaches on margin line numbers"
                    ),
                    snippet: format!("<wp:posOffset>{offset}</wp:posOffset>"),
                });
            }
        } else {
            self.pending_borderless_tables.clear();
            self.pending_neg_anchors.clear();
        }
    }

    fn on_event(&mut self, ev: &Event<'_>) {
        match ev {
            Event::Start(e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    self.fallback_depth += 1;
                    return;
                }
                if self.fallback_depth > 0 {
                    return;
                }
                match qname {
                    "w:pPrChange" => self.ppr_change_depth += 1,
                    "w:rPrChange" => self.rpr_change_depth += 1,
                    "w:sectPrChange" => self.sect_pr_change_depth += 1,
                    "w:p" => {
                        let idx = self.next_para_idx;
                        self.next_para_idx += 1;
                        self.p_stack.push(idx);
                        for t in &mut self.tbl_stack {
                            t.para_count += 1;
                            if t.first_para_idx.is_none() {
                                t.first_para_idx = Some(idx);
                            }
                        }
                        let mut info = ScannedParaFmt::default();
                        if self.fld_stack.iter().any(|&active| active) {
                            info.in_zotero_bibl_field = true;
                        }
                        self.para_scans.insert(idx, info);
                    }
                    "w:pPr"
                        if !self.p_stack.is_empty()
                            && self.ppr_change_depth == 0
                            && self.rpr_change_depth == 0 =>
                    {
                        self.ppr_depth += 1;
                    }
                    "m:oMath" | "m:oMathPara" => self.math_depth += 1,
                    "w:del" | "w:moveFrom" if self.ppr_depth == 0 => self.del_depth += 1,
                    "w:r"
                        if !self.p_stack.is_empty()
                            && self.ppr_depth == 0
                            && self.math_depth == 0
                            && self.del_depth == 0 =>
                    {
                        if self.fmt_run_depth == 0 {
                            self.fmt_cur_run = Some(ScannedRunFmt::default());
                            self.fmt_in_run_rpr = false;
                        }
                        self.fmt_run_depth += 1;
                    }
                    "w:docGrid" if self.sect_pr_change_depth == 0 && self.fmt_sect_depth == 1 => {
                        let is_default = wordx_span::attr_value_lossy(e, "w:type")
                            .is_some_and(|v| v.trim().eq_ignore_ascii_case("default"));
                        let has_pitch = wordx_span::attr_value_lossy(e, "w:linePitch")
                            .and_then(|v| v.trim().parse::<u64>().ok())
                            .is_some_and(|p| p > 0);
                        if !is_default && has_pitch {
                            self.any_active_line_pitch = true;
                        }
                    }
                    "w:t" if self.fmt_cur_run.is_some() => self.fmt_in_wt = true,
                    "w:tbl" => self.tbl_stack.push(PendingTableScan::default()),
                    "w:tc" => self.tc_stack.push(PendingTcFitScan::default()),
                    "w:tcPr" if !self.tc_stack.is_empty() => {
                        if let Some(tc) = self.tc_stack.last_mut() {
                            tc.tc_pr_depth += 1;
                        }
                    }
                    "w:tcPrChange" if self.tc_stack.last().is_some_and(|tc| tc.tc_pr_depth > 0) => {
                        if let Some(tc) = self.tc_stack.last_mut() {
                            tc.tc_pr_change_depth += 1;
                        }
                    }
                    "w:tcFitText"
                        if self.tc_stack.last().is_some_and(|tc| {
                            tc.tc_pr_depth == 1 && tc.tc_pr_change_depth == 0
                        }) =>
                    {
                        if parse_xml_on_off(e)
                            && let Some(tc) = self.tc_stack.last_mut()
                        {
                            tc.has_tc_fit_text = true;
                        }
                    }
                    "w:tblPr" if !self.tbl_stack.is_empty() && self.p_stack.is_empty() => {
                        self.tbl_pr_depth += 1;
                    }
                    "w:tblBorders" if self.tbl_pr_depth > 0 => {
                        self.tbl_borders_depth += 1;
                        if let Some(t) = self.tbl_stack.last_mut() {
                            t.tbl_borders_present = true;
                        }
                    }
                    "w:numPr" if self.ppr_depth == 1 && self.ppr_change_depth == 0 => {
                        self.numpr_depth += 1;
                    }
                    "w:sectPr" => {
                        if self.fmt_sect_depth == 0 {
                            self.cur_sect_has_linenum = false;
                        }
                        self.fmt_sect_depth += 1;
                    }
                    "w:lnNumType" if self.fmt_sect_depth == 1 && self.sect_pr_change_depth == 0 => {
                        let count_zero = wordx_span::attr_value_lossy(e, "w:countBy")
                            .is_some_and(|v| v.trim() == "0");
                        if !count_zero {
                            self.cur_sect_has_linenum = true;
                        }
                    }
                    "w:fldSimple" => {
                        if let Some(p_idx) = self.p_stack.last().copied()
                            && wordx_span::attr_value_lossy(e, "w:instr")
                                .is_some_and(|s| s.contains("ZOTERO_BIBL"))
                            && let Some(info) = self.para_scans.get_mut(&p_idx)
                        {
                            info.in_zotero_bibl_field = true;
                        }
                    }
                    "w:rPr"
                        if self.fmt_cur_run.is_some()
                            && self.fmt_run_depth == 1
                            && self.rpr_change_depth == 0 =>
                    {
                        self.fmt_in_run_rpr = true;
                    }
                    "w:instrText" if !self.p_stack.is_empty() => {
                        self.in_instr = true;
                        self.instr_buf.clear();
                    }
                    "wp:anchor" => self.anchor_depth += 1,
                    "wp:positionH" if self.anchor_depth > 0 => self.cur_anchor_axis = "H",
                    "wp:positionV" if self.anchor_depth > 0 => self.cur_anchor_axis = "V",
                    "wp:posOffset" if self.anchor_depth > 0 => {
                        self.in_pos_offset = true;
                        self.pos_offset_buf.clear();
                    }
                    _ => apply_scan_leaf_props(
                        e,
                        self.ppr_depth,
                        self.ppr_change_depth,
                        self.numpr_depth,
                        self.fmt_in_run_rpr,
                        self.rpr_change_depth,
                        &self.p_stack,
                        &mut self.para_scans,
                        &mut self.fmt_cur_run,
                    ),
                }
            }
            Event::Empty(e) if self.fallback_depth == 0 => match e.name().as_ref() {
                "w:p" => {
                    let idx = self.next_para_idx;
                    self.next_para_idx += 1;
                    for t in &mut self.tbl_stack {
                        t.para_count += 1;
                        if t.first_para_idx.is_none() {
                            t.first_para_idx = Some(idx);
                        }
                    }
                }
                "w:docGrid" if self.sect_pr_change_depth == 0 && self.fmt_sect_depth == 1 => {
                    let is_default = wordx_span::attr_value_lossy(e, "w:type")
                        .is_some_and(|v| v.trim().eq_ignore_ascii_case("default"));
                    let has_pitch = wordx_span::attr_value_lossy(e, "w:linePitch")
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .is_some_and(|p| p > 0);
                    if !is_default && has_pitch {
                        self.any_active_line_pitch = true;
                    }
                }
                "w:tblStyle" if self.tbl_pr_depth > 0 => {
                    if let Some(t) = self.tbl_stack.last_mut() {
                        t.tbl_style = wordx_span::attr_value_lossy(e, "w:val");
                    }
                }
                "w:tblBorders" if self.tbl_pr_depth > 0 => {
                    if let Some(t) = self.tbl_stack.last_mut() {
                        t.tbl_borders_present = true;
                    }
                }
                "w:top" | "w:left" | "w:bottom" | "w:right" | "w:insideH" | "w:insideV"
                    if self.tbl_borders_depth > 0 =>
                {
                    if let Some(v) = wordx_span::attr_value_lossy(e, "w:val") {
                        let low = v.trim().to_ascii_lowercase();
                        if !low.is_empty()
                            && low != "none"
                            && low != "nil"
                            && let Some(t) = self.tbl_stack.last_mut()
                        {
                            t.any_real_border = true;
                        }
                    }
                }
                "w:lnNumType" if self.fmt_sect_depth == 1 && self.sect_pr_change_depth == 0 => {
                    let count_zero = wordx_span::attr_value_lossy(e, "w:countBy")
                        .is_some_and(|v| v.trim() == "0");
                    if !count_zero {
                        self.cur_sect_has_linenum = true;
                    }
                }
                "w:fldChar" => {
                    if let Some(kind) = wordx_span::attr_value_lossy(e, "w:fldCharType") {
                        match kind.as_str() {
                            "begin" => {
                                self.fld_stack.push(false);
                                self.fld_wait_instr.push(true);
                            }
                            "separate" => {
                                if let Some(w) = self.fld_wait_instr.last_mut() {
                                    *w = false;
                                }
                                if self.fld_stack.last().copied() == Some(true)
                                    && let Some(&p_idx) = self.p_stack.last()
                                    && let Some(info) = self.para_scans.get_mut(&p_idx)
                                {
                                    info.in_zotero_bibl_field = true;
                                }
                            }
                            "end" => {
                                self.fld_stack.pop();
                                self.fld_wait_instr.pop();
                            }
                            _ => {}
                        }
                    }
                }
                "w:tcFitText"
                    if self
                        .tc_stack
                        .last()
                        .is_some_and(|tc| tc.tc_pr_depth == 1 && tc.tc_pr_change_depth == 0) =>
                {
                    if parse_xml_on_off(e)
                        && let Some(tc) = self.tc_stack.last_mut()
                    {
                        tc.has_tc_fit_text = true;
                    }
                }
                _ => apply_scan_leaf_props(
                    e,
                    self.ppr_depth,
                    self.ppr_change_depth,
                    self.numpr_depth,
                    self.fmt_in_run_rpr,
                    self.rpr_change_depth,
                    &self.p_stack,
                    &mut self.para_scans,
                    &mut self.fmt_cur_run,
                ),
            },
            Event::Text(e) if self.fallback_depth == 0 => {
                if self.fmt_in_wt {
                    if let Some(r) = self.fmt_cur_run.as_mut() {
                        r.text.push_str(&e.xml10_content());
                    }
                } else if self.in_instr {
                    self.instr_buf.push_str(&e.xml10_content());
                } else if self.in_pos_offset {
                    self.pos_offset_buf.push_str(&e.xml10_content());
                }
            }
            Event::GeneralRef(e) if self.fallback_depth == 0 => {
                if (self.fmt_in_wt || self.in_instr || self.in_pos_offset)
                    && let Ok(t) = wordx_span::decode_general_ref(e)
                {
                    if self.fmt_in_wt {
                        if let Some(r) = self.fmt_cur_run.as_mut() {
                            r.text.push_str(&t);
                        }
                    } else if self.in_instr {
                        self.instr_buf.push_str(&t);
                    } else if self.in_pos_offset {
                        self.pos_offset_buf.push_str(&t);
                    }
                }
            }
            Event::End(e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    self.fallback_depth = self.fallback_depth.saturating_sub(1);
                    return;
                }
                if self.fallback_depth > 0 {
                    return;
                }
                match qname {
                    "w:t" => self.fmt_in_wt = false,
                    "w:r"
                        if !self.p_stack.is_empty()
                            && self.ppr_depth == 0
                            && self.math_depth == 0
                            && self.del_depth == 0
                            && self.fmt_run_depth > 0 =>
                    {
                        self.fmt_run_depth -= 1;
                        if self.fmt_run_depth == 0 {
                            if let Some(r) = self.fmt_cur_run.take() {
                                if r.text.chars().any(is_cjk_char)
                                    && let Some(tc) = self.tc_stack.last_mut()
                                    && tc.first_cjk_para_idx.is_none()
                                {
                                    tc.first_cjk_para_idx = self.p_stack.last().copied();
                                    tc.first_cjk_snippet =
                                        r.text.trim().chars().take(100).collect();
                                }
                                if let Some(&p_idx) = self.p_stack.last()
                                    && let Some(info) = self.para_scans.get_mut(&p_idx)
                                {
                                    info.runs.push(r);
                                }
                            }
                            self.fmt_in_run_rpr = false;
                            self.fmt_in_wt = false;
                        }
                    }
                    "w:pPrChange" => {
                        self.ppr_change_depth = self.ppr_change_depth.saturating_sub(1);
                    }
                    "w:rPrChange" => {
                        self.rpr_change_depth = self.rpr_change_depth.saturating_sub(1);
                    }
                    "w:sectPrChange" => {
                        self.sect_pr_change_depth = self.sect_pr_change_depth.saturating_sub(1);
                    }
                    "w:pPr"
                        if !self.p_stack.is_empty()
                            && self.ppr_change_depth == 0
                            && self.rpr_change_depth == 0 =>
                    {
                        self.ppr_depth = self.ppr_depth.saturating_sub(1);
                    }
                    "m:oMath" | "m:oMathPara" => {
                        self.math_depth = self.math_depth.saturating_sub(1);
                    }
                    "w:del" | "w:moveFrom" if self.ppr_depth == 0 => {
                        self.del_depth = self.del_depth.saturating_sub(1);
                    }
                    "w:p" => {
                        self.p_stack.pop();
                    }
                    "w:tblBorders" => {
                        self.tbl_borders_depth = self.tbl_borders_depth.saturating_sub(1);
                    }
                    "w:tblPr" if self.tbl_pr_depth > 0 && self.p_stack.is_empty() => {
                        self.tbl_pr_depth = self.tbl_pr_depth.saturating_sub(1);
                    }
                    "w:tcPrChange"
                        if self
                            .tc_stack
                            .last()
                            .is_some_and(|tc| tc.tc_pr_change_depth > 0) =>
                    {
                        if let Some(tc) = self.tc_stack.last_mut() {
                            tc.tc_pr_change_depth = tc.tc_pr_change_depth.saturating_sub(1);
                        }
                    }
                    "w:tcPr" if self.tc_stack.last().is_some_and(|tc| tc.tc_pr_depth > 0) => {
                        if let Some(tc) = self.tc_stack.last_mut() {
                            tc.tc_pr_depth = tc.tc_pr_depth.saturating_sub(1);
                        }
                    }
                    "w:tc" => {
                        if let Some(tc) = self.tc_stack.pop()
                            && tc.has_tc_fit_text
                            && let Some(p_idx) = tc.first_cjk_para_idx
                        {
                            self.fit_text_issues.push(LintIssue {
                                code: "CJK_TABLE_FIT_TEXT".to_string(),
                                severity: LintSeverity::Warning,
                                para_idx: Some(p_idx),
                                message: "table cell contains <w:tcFitText/> alongside CJK text, causing character squishing/overlap; clear with `wordx table props --fit-text false` (and `wordx format text --clear-char-spacing` if character spacing/scaling persists)".to_string(),
                                snippet: tc.first_cjk_snippet,
                            });
                        }
                    }
                    "w:tbl" => {
                        if let Some(t) = self.tbl_stack.pop() {
                            let borderless = if t.tbl_borders_present {
                                !t.any_real_border
                            } else {
                                !t.tbl_style
                                    .as_deref()
                                    .is_some_and(|st| self.is_grid_style(st))
                            };
                            if borderless && t.para_count >= 2 {
                                self.pending_borderless_tables.push((
                                    t.first_para_idx,
                                    format!(
                                        "borderless layout table ({} paragraphs)",
                                        t.para_count
                                    ),
                                ));
                            }
                        }
                    }
                    "w:sectPr" => {
                        self.fmt_sect_depth = self.fmt_sect_depth.saturating_sub(1);
                        if self.fmt_sect_depth == 0 {
                            self.flush_section();
                            self.cur_sect_has_linenum = false;
                        }
                    }
                    "wp:posOffset" if self.in_pos_offset => {
                        self.in_pos_offset = false;
                        if let Ok(val) = self.pos_offset_buf.trim().parse::<i64>()
                            && val < 0
                        {
                            self.pending_neg_anchors.push((
                                self.p_stack.last().copied(),
                                val,
                                self.cur_anchor_axis,
                            ));
                        }
                        self.pos_offset_buf.clear();
                    }
                    "wp:anchor" => self.anchor_depth = self.anchor_depth.saturating_sub(1),
                    "w:instrText" if self.in_instr => {
                        self.in_instr = false;
                        if self.instr_buf.contains("ZOTERO_BIBL")
                            && self.fld_wait_instr.last().copied() == Some(true)
                            && let Some(flag) = self.fld_stack.last_mut()
                        {
                            *flag = true;
                        }
                        self.instr_buf.clear();
                    }
                    "w:rPr"
                        if self.fmt_cur_run.is_some()
                            && self.fmt_run_depth == 1
                            && self.rpr_change_depth == 0 =>
                    {
                        self.fmt_in_run_rpr = false;
                    }
                    "w:numPr" if self.ppr_change_depth == 0 => {
                        self.numpr_depth = self.numpr_depth.saturating_sub(1);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// Single-pass parsed scan of `word/document.xml` shared across all lint rules
/// (`W001`, `FONT_PLATFORM_DRIFT`, `FONT_MOJIBAKE`, `FONT001`/`FONT002`, `CJK_LAYOUT_DRIFT`,
/// `PAG001`/`PAG002`, `ACR001`/`ACR002`, `SYM001`, format/numbering/layout rules,
/// `PAG_RESTART_CONTINUITY`/`PAG_SECTION_LINK`, `FIELD_UPDATE_ON_OPEN`, `WIN_NESTED_SDT`,
/// `WIN_MISSING_NOTES_PART`, `CITE_NAKED_SUPERSCRIPT`, and `FMT_SUPERSCRIPT_LEAK`).
pub struct LintXmlScan {
    pub(super) w001_issues: Vec<LintIssue>,
    pub(super) doc_font_acc: BTreeMap<String, FontAccum>,
    pub(super) doc_used_rfonts: BTreeSet<String>,
    pub(super) doc_mojibake: BTreeMap<String, MojibakeAccum>,
    pub(super) cjk_stats: CjkLayoutStats,
    pub(super) inline_para_pagination: Vec<InlineParaPagination>,
    pub(super) nested_sdts: Vec<(Option<usize>, String)>,
    pub(super) has_footnote_pr: bool,
    pub(super) has_endnote_pr: bool,
    // Academic / Nature / Submission profile fields
    pub(super) para_scans: HashMap<usize, ScannedParaFmt>,
    pub(super) any_active_line_pitch: bool,
    pub(super) linenum_issues: Vec<LintIssue>,
    pub(super) fit_text_issues: Vec<LintIssue>,
    pub(super) body_section_slots: Vec<crate::layout::SectPrSlot>,
    pub(super) dirty_field_count: usize,
    pub(super) first_dirty_para: Option<usize>,
    pub(super) first_dirty_snippet: String,
    pub(super) sup_paragraphs: Vec<ScannedSupParagraph>,
}

impl LintXmlScan {
    /// Scans `word/document.xml` in a single `quick_xml::Reader` pass for the given `profile`.
    pub fn scan(
        xml: &str,
        index: &DocumentIndex,
        styles: &StylesLintCache,
        profile: LintProfile,
    ) -> Self {
        record_doc_xml_scan();

        let include_academic = matches!(
            profile,
            LintProfile::Academic | LintProfile::Nature | LintProfile::Submission
        );

        let mut spacing_rfonts = SpacingAndRfontsScanner::new(true, true, true, true);
        let mut sdt_note = NestedSdtAndNotePrScanner::default();
        let mut inline_pag = InlineParaPaginationScanner::with_capacity(index.paragraphs.len());
        let mut dirty = include_academic.then(DirtyFieldScanner::default);
        let mut fmt_layout = include_academic.then(|| {
            FormatLayoutScanner::new(index.paragraphs.len(), &styles.bordered_table_styles)
        });
        let mut body_sections = include_academic.then(crate::layout::BodySectionSlotScanner::new);
        let mut superscript = include_academic.then(|| SuperscriptXmlScanner::new(index));

        let mut reader = Reader::from_str(xml);
        reader.config_mut().trim_text(false);

        loop {
            let ev_start = reader.buffer_position() as usize;
            let ev = reader.read_event();
            let ev_end = reader.buffer_position() as usize;
            match ev {
                Ok(Event::Eof) | Err(_) => break,
                Ok(ev) => {
                    spacing_rfonts.on_event(&ev);
                    sdt_note.on_event(&ev);
                    inline_pag.on_event(&ev);
                    if let Some(d) = dirty.as_mut() {
                        d.on_event(&ev, xml, ev_start, ev_end);
                    }
                    if let Some(f) = fmt_layout.as_mut() {
                        f.on_event(&ev);
                    }
                    if let Some(b) = body_sections.as_mut() {
                        b.on_event(&ev, ev_start, ev_end);
                    }
                    if let Some(s) = superscript.as_mut() {
                        s.on_event(&ev, ev_start, ev_end);
                    }
                }
            }
        }

        let (para_scans, any_active_line_pitch, linenum_issues, fit_text_issues) =
            if let Some(f) = fmt_layout {
                (
                    f.para_scans,
                    f.any_active_line_pitch,
                    f.linenum_issues,
                    f.fit_text_issues,
                )
            } else {
                (HashMap::new(), false, Vec::new(), Vec::new())
            };
        let (dirty_field_count, first_dirty_para, first_dirty_snippet) = if let Some(d) = dirty {
            (
                d.dirty_field_count,
                d.first_dirty_para,
                d.first_dirty_snippet,
            )
        } else {
            (0, None, String::new())
        };

        Self {
            w001_issues: spacing_rfonts.w001_issues,
            doc_font_acc: spacing_rfonts.font_acc,
            doc_used_rfonts: spacing_rfonts.used_rfonts,
            doc_mojibake: spacing_rfonts.mojibake,
            cjk_stats: spacing_rfonts.cjk_stats,
            inline_para_pagination: inline_pag.paragraphs,
            nested_sdts: sdt_note.nested_sdts,
            has_footnote_pr: sdt_note.has_footnote_pr,
            has_endnote_pr: sdt_note.has_endnote_pr,
            para_scans,
            any_active_line_pitch,
            linenum_issues,
            fit_text_issues,
            body_section_slots: body_sections.map_or_else(Vec::new, |b| b.finish()),
            dirty_field_count,
            first_dirty_para,
            first_dirty_snippet,
            sup_paragraphs: superscript.map_or_else(Vec::new, |s| s.finish()),
        }
    }
}
