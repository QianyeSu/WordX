use std::collections::{BTreeMap, BTreeSet};

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

use super::fonts::{
    FontAccum, MojibakeAccum, commit_rfonts_slots, detect_mojibake_font, extract_rfonts_slots,
};
use super::record_styles_xml_scan;

#[derive(Default)]
pub(super) struct StylePaginationNode {
    pub(super) name: Option<String>,
    pub(super) based_on: Option<String>,
    pub(super) outline_lvl: Option<u8>,
    pub(super) keep_next: Option<bool>,
    pub(super) widow_control: Option<bool>,
}

#[derive(Default)]
pub(super) struct StylesPaginationInfo {
    pub(super) default_keep_next: Option<bool>,
    pub(super) default_widow_control: Option<bool>,
    pub(super) styles: BTreeMap<String, StylePaginationNode>,
}

impl StylesPaginationInfo {
    pub(super) fn resolve_heading_level(
        &self,
        style_id: Option<&str>,
        inline: &super::xml_scan::InlineParaPagination,
    ) -> Option<u8> {
        if let Some(lvl) = inline.outline_lvl {
            return (lvl <= 8).then_some(lvl + 1);
        }
        if let Some(mut cur) = style_id {
            let mut visited: BTreeSet<&str> = BTreeSet::new();
            for _ in 0..32 {
                if !visited.insert(cur) {
                    break;
                }
                if let Some(node) = self.styles.get(cur) {
                    if let Some(lvl) = node.outline_lvl {
                        return (lvl <= 8).then_some(lvl + 1);
                    }
                    if let Some(lvl) =
                        crate::stats::infer_heading_level_from_name(cur).or_else(|| {
                            node.name
                                .as_deref()
                                .and_then(crate::stats::infer_heading_level_from_name)
                        })
                    {
                        return Some(lvl);
                    }
                    match node.based_on.as_deref() {
                        Some(parent) => cur = parent,
                        None => break,
                    }
                } else {
                    return crate::stats::infer_heading_level_from_name(cur);
                }
            }
        }
        None
    }

    pub(super) fn resolve_para_pagination(
        &self,
        style_id: Option<&str>,
        inline: &super::xml_scan::InlineParaPagination,
    ) -> (bool, bool, bool) {
        let mut chain_outline_lvl: Option<u8> = None;
        let mut chain_heading_name = false;
        let mut chain_keep_next: Option<bool> = None;
        let mut chain_widow_control: Option<bool> = None;

        if let Some(mut cur) = style_id {
            let mut visited: BTreeSet<&str> = BTreeSet::new();
            for _ in 0..32 {
                if !visited.insert(cur) {
                    break;
                }
                if crate::stats::infer_heading_level_from_name(cur).is_some() {
                    chain_heading_name = true;
                }
                let Some(node) = self.styles.get(cur) else {
                    break;
                };
                if node
                    .name
                    .as_deref()
                    .and_then(crate::stats::infer_heading_level_from_name)
                    .is_some()
                {
                    chain_heading_name = true;
                }
                if chain_outline_lvl.is_none() {
                    chain_outline_lvl = node.outline_lvl;
                }
                if chain_keep_next.is_none() {
                    chain_keep_next = node.keep_next;
                }
                if chain_widow_control.is_none() {
                    chain_widow_control = node.widow_control;
                }
                match node.based_on.as_deref() {
                    Some(parent) => cur = parent,
                    None => break,
                }
            }
        }

        let is_heading = if let Some(lvl) = inline.outline_lvl {
            lvl <= 8
        } else if let Some(lvl) = chain_outline_lvl {
            lvl <= 8
        } else {
            chain_heading_name
        };

        let effective_keep_next = inline
            .keep_next
            .or(chain_keep_next)
            .or(self.default_keep_next)
            .unwrap_or(false);
        let effective_widow_control = inline
            .widow_control
            .or(chain_widow_control)
            .or(self.default_widow_control)
            .unwrap_or(true);

        (is_heading, effective_keep_next, effective_widow_control)
    }
}

#[derive(Default)]
pub(super) struct TocStyleNode {
    pub(super) name: Option<String>,
    pub(super) based_on: Option<String>,
    pub(super) has_right_dot_leader_tab: bool,
    pub(super) clears_tabs: bool,
    pub(super) font_ascii: Option<String>,
    pub(super) font_hansi: Option<String>,
    pub(super) font_east_asia: Option<String>,
    pub(super) font_cs: Option<String>,
}

#[derive(Default)]
pub(super) struct TocStylesCatalog {
    pub(super) default_ascii: Option<String>,
    pub(super) default_hansi: Option<String>,
    pub(super) default_east_asia: Option<String>,
    pub(super) default_cs: Option<String>,
    pub(super) styles: BTreeMap<String, TocStyleNode>,
}

#[derive(Default)]
pub(super) struct StylesPaginationScanner {
    info: StylesPaginationInfo,
    fallback_depth: usize,
    ppr_change_depth: usize,
    in_doc_defaults: bool,
    in_ppr_default: bool,
    in_default_ppr: bool,
    cur_style_id: Option<String>,
    cur_node: StylePaginationNode,
    in_style_ppr: bool,
}

impl StylesPaginationScanner {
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
                if qname == "w:pPrChange" {
                    self.ppr_change_depth += 1;
                    return;
                }
                if self.ppr_change_depth > 0 {
                    return;
                }
                match qname {
                    "w:docDefaults" => self.in_doc_defaults = true,
                    "w:pPrDefault" if self.in_doc_defaults => self.in_ppr_default = true,
                    "w:pPr" if self.in_ppr_default => self.in_default_ppr = true,
                    "w:keepNext" if self.in_default_ppr => {
                        self.info.default_keep_next = Some(wordx_span::parse_on_off_raw(e));
                    }
                    "w:widowControl" if self.in_default_ppr => {
                        self.info.default_widow_control = Some(wordx_span::parse_on_off_raw(e));
                    }
                    "w:style" => {
                        let is_para = wordx_span::attr_value_lossy(e, "w:type")
                            .is_none_or(|t| t.trim() == "paragraph");
                        self.cur_style_id = if is_para {
                            wordx_span::attr_value_lossy(e, "w:styleId")
                        } else {
                            None
                        };
                        self.cur_node = StylePaginationNode::default();
                        self.in_style_ppr = false;
                    }
                    "w:name" if self.cur_style_id.is_some() && !self.in_style_ppr => {
                        if let Some(v) = wordx_span::attr_value_lossy(e, "w:val") {
                            self.cur_node.name = Some(v);
                        }
                    }
                    "w:basedOn" if self.cur_style_id.is_some() && !self.in_style_ppr => {
                        if let Some(v) = wordx_span::attr_value_lossy(e, "w:val") {
                            self.cur_node.based_on = Some(v);
                        }
                    }
                    "w:pPr" if self.cur_style_id.is_some() => self.in_style_ppr = true,
                    "w:outlineLvl" if self.in_style_ppr => {
                        if let Some(v) = wordx_span::attr_value_lossy(e, "w:val")
                            .and_then(|s| s.trim().parse::<u8>().ok())
                        {
                            self.cur_node.outline_lvl = Some(v);
                        }
                    }
                    "w:keepNext" if self.in_style_ppr => {
                        self.cur_node.keep_next = Some(wordx_span::parse_on_off_raw(e));
                    }
                    "w:widowControl" if self.in_style_ppr => {
                        self.cur_node.widow_control = Some(wordx_span::parse_on_off_raw(e));
                    }
                    _ => {}
                }
            }
            Event::Empty(e) => {
                if self.fallback_depth > 0 || self.ppr_change_depth > 0 {
                    return;
                }
                match e.name().as_ref() {
                    "w:keepNext" if self.in_default_ppr => {
                        self.info.default_keep_next = Some(wordx_span::parse_on_off_raw(e));
                    }
                    "w:widowControl" if self.in_default_ppr => {
                        self.info.default_widow_control = Some(wordx_span::parse_on_off_raw(e));
                    }
                    "w:style" => {
                        let is_para = wordx_span::attr_value_lossy(e, "w:type")
                            .is_none_or(|t| t.trim() == "paragraph");
                        if is_para && let Some(id) = wordx_span::attr_value_lossy(e, "w:styleId") {
                            self.info.styles.insert(id, StylePaginationNode::default());
                        }
                    }
                    "w:name" if self.cur_style_id.is_some() && !self.in_style_ppr => {
                        if let Some(v) = wordx_span::attr_value_lossy(e, "w:val") {
                            self.cur_node.name = Some(v);
                        }
                    }
                    "w:basedOn" if self.cur_style_id.is_some() && !self.in_style_ppr => {
                        if let Some(v) = wordx_span::attr_value_lossy(e, "w:val") {
                            self.cur_node.based_on = Some(v);
                        }
                    }
                    "w:outlineLvl" if self.in_style_ppr => {
                        if let Some(v) = wordx_span::attr_value_lossy(e, "w:val")
                            .and_then(|s| s.trim().parse::<u8>().ok())
                        {
                            self.cur_node.outline_lvl = Some(v);
                        }
                    }
                    "w:keepNext" if self.in_style_ppr => {
                        self.cur_node.keep_next = Some(wordx_span::parse_on_off_raw(e));
                    }
                    "w:widowControl" if self.in_style_ppr => {
                        self.cur_node.widow_control = Some(wordx_span::parse_on_off_raw(e));
                    }
                    _ => {}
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
                if qname == "w:pPrChange" {
                    self.ppr_change_depth = self.ppr_change_depth.saturating_sub(1);
                    return;
                }
                if self.ppr_change_depth > 0 {
                    return;
                }
                match qname {
                    "w:pPr" if self.in_default_ppr => self.in_default_ppr = false,
                    "w:pPrDefault" => self.in_ppr_default = false,
                    "w:docDefaults" => self.in_doc_defaults = false,
                    "w:pPr" if self.in_style_ppr => self.in_style_ppr = false,
                    "w:style" => {
                        if let Some(id) = self.cur_style_id.take() {
                            self.info
                                .styles
                                .insert(id, std::mem::take(&mut self.cur_node));
                        }
                        self.in_style_ppr = false;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    pub(super) fn finish(self) -> StylesPaginationInfo {
        self.info
    }
}

#[derive(Default)]
pub(super) struct BorderedTableStylesScanner {
    out: BTreeSet<String>,
    fallback_depth: usize,
    cur_tbl_id: Option<String>,
    in_tbl_borders: bool,
    has_real_border: bool,
}

impl BorderedTableStylesScanner {
    fn is_real_border(e: &BytesStart<'_>) -> bool {
        wordx_span::attr_value_lossy(e, "w:val").is_some_and(|v| {
            let low = v.trim().to_ascii_lowercase();
            !low.is_empty() && low != "none" && low != "nil"
        })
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
                if qname == "w:style" {
                    let is_tbl =
                        wordx_span::attr_value_lossy(e, "w:type").as_deref() == Some("table");
                    self.cur_tbl_id = if is_tbl {
                        wordx_span::attr_value_lossy(e, "w:styleId")
                    } else {
                        None
                    };
                    self.in_tbl_borders = false;
                    self.has_real_border = false;
                } else if qname == "w:tblBorders" && self.cur_tbl_id.is_some() {
                    self.in_tbl_borders = true;
                } else if self.in_tbl_borders
                    && matches!(
                        qname,
                        "w:top" | "w:left" | "w:bottom" | "w:right" | "w:insideH" | "w:insideV"
                    )
                    && Self::is_real_border(e)
                {
                    self.has_real_border = true;
                }
            }
            Event::Empty(e) => {
                if self.fallback_depth > 0 {
                    return;
                }
                if self.in_tbl_borders
                    && matches!(
                        e.name().as_ref(),
                        "w:top" | "w:left" | "w:bottom" | "w:right" | "w:insideH" | "w:insideV"
                    )
                    && Self::is_real_border(e)
                {
                    self.has_real_border = true;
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
                if qname == "w:tblBorders" {
                    self.in_tbl_borders = false;
                } else if qname == "w:style" {
                    if let Some(id) = self.cur_tbl_id.take()
                        && self.has_real_border
                    {
                        self.out.insert(id.to_ascii_lowercase());
                    }
                    self.in_tbl_borders = false;
                    self.has_real_border = false;
                }
            }
            _ => {}
        }
    }

    pub(super) fn finish(self) -> BTreeSet<String> {
        self.out
    }
}

#[derive(Default)]
pub(super) struct TocStylesScanner {
    cat: TocStylesCatalog,
    fallback_depth: usize,
    pr_change_depth: usize,
    in_doc_defaults: bool,
    in_rpr_default: bool,
    in_default_rpr: bool,
    in_style: bool,
    style_depth: usize,
    cur_id: String,
    cur_is_para: bool,
    cur_node: TocStyleNode,
    in_style_ppr: bool,
    in_style_tabs: bool,
    in_style_rpr: bool,
}

impl TocStylesScanner {
    fn record_rfonts(
        e: &BytesStart<'_>,
        ascii: &mut Option<String>,
        hansi: &mut Option<String>,
        east_asia: &mut Option<String>,
        cs: &mut Option<String>,
    ) {
        if let Some(v) = wordx_span::attr_value_lossy(e, "w:ascii") {
            let t = v.trim();
            if !t.is_empty() && ascii.is_none() {
                *ascii = Some(t.to_string());
            }
        }
        if let Some(v) = wordx_span::attr_value_lossy(e, "w:hAnsi") {
            let t = v.trim();
            if !t.is_empty() && hansi.is_none() {
                *hansi = Some(t.to_string());
            }
        }
        if let Some(v) = wordx_span::attr_value_lossy(e, "w:eastAsia") {
            let t = v.trim();
            if !t.is_empty() && east_asia.is_none() {
                *east_asia = Some(t.to_string());
            }
        }
        if let Some(v) = wordx_span::attr_value_lossy(e, "w:cs") {
            let t = v.trim();
            if !t.is_empty() && cs.is_none() {
                *cs = Some(t.to_string());
            }
        }
    }

    fn record_tab(e: &BytesStart<'_>, node: &mut TocStyleNode) {
        let val = wordx_span::attr_value_lossy(e, "w:val")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if val == "clear" {
            node.clears_tabs = true;
            return;
        }
        let leader = wordx_span::attr_value_lossy(e, "w:leader")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let pos_ok = wordx_span::attr_value_lossy(e, "w:pos")
            .and_then(|v| v.trim().parse::<i64>().ok())
            .is_some_and(|p| p > 0);
        if val == "right" && leader == "dot" && pos_ok {
            node.has_right_dot_leader_tab = true;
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
                if matches!(qname, "w:pPrChange" | "w:rPrChange") {
                    self.pr_change_depth += 1;
                    if self.in_style {
                        self.style_depth += 1;
                    }
                    return;
                }
                if self.pr_change_depth > 0 {
                    if self.in_style {
                        self.style_depth += 1;
                    }
                    return;
                }
                if qname == "w:docDefaults" {
                    self.in_doc_defaults = true;
                } else if self.in_doc_defaults {
                    match qname {
                        "w:rPrDefault" => self.in_rpr_default = true,
                        "w:rPr" if self.in_rpr_default => self.in_default_rpr = true,
                        "w:rFonts" if self.in_default_rpr => Self::record_rfonts(
                            e,
                            &mut self.cat.default_ascii,
                            &mut self.cat.default_hansi,
                            &mut self.cat.default_east_asia,
                            &mut self.cat.default_cs,
                        ),
                        _ => {}
                    }
                } else if qname == "w:style" && !self.in_style {
                    self.in_style = true;
                    self.style_depth = 1;
                    self.cur_id = wordx_span::attr_value_lossy(e, "w:styleId").unwrap_or_default();
                    self.cur_is_para = wordx_span::attr_value_lossy(e, "w:type")
                        .is_none_or(|t| t.trim().eq_ignore_ascii_case("paragraph"));
                    self.cur_node = TocStyleNode::default();
                    self.in_style_ppr = false;
                    self.in_style_tabs = false;
                    self.in_style_rpr = false;
                } else if self.in_style {
                    self.style_depth += 1;
                    if self.style_depth == 2 {
                        match qname {
                            "w:name" => {
                                self.cur_node.name = wordx_span::attr_value_lossy(e, "w:val")
                            }
                            "w:basedOn" => {
                                self.cur_node.based_on = wordx_span::attr_value_lossy(e, "w:val")
                            }
                            "w:pPr" => self.in_style_ppr = true,
                            "w:rPr" => self.in_style_rpr = true,
                            _ => {}
                        }
                    } else if self.in_style_ppr && self.style_depth == 3 && qname == "w:tabs" {
                        self.in_style_tabs = true;
                    } else if self.in_style_tabs && self.style_depth == 4 && qname == "w:tab" {
                        Self::record_tab(e, &mut self.cur_node);
                    } else if self.in_style_rpr && self.style_depth == 3 && qname == "w:rFonts" {
                        Self::record_rfonts(
                            e,
                            &mut self.cur_node.font_ascii,
                            &mut self.cur_node.font_hansi,
                            &mut self.cur_node.font_east_asia,
                            &mut self.cur_node.font_cs,
                        );
                    }
                }
            }
            Event::Empty(e) => {
                if self.fallback_depth > 0 || self.pr_change_depth > 0 {
                    return;
                }
                let qn = e.name();
                let qname = qn.as_ref();
                if self.in_doc_defaults {
                    if self.in_default_rpr && qname == "w:rFonts" {
                        Self::record_rfonts(
                            e,
                            &mut self.cat.default_ascii,
                            &mut self.cat.default_hansi,
                            &mut self.cat.default_east_asia,
                            &mut self.cat.default_cs,
                        );
                    }
                } else if self.in_style {
                    if self.style_depth == 1 {
                        match qname {
                            "w:name" => {
                                self.cur_node.name = wordx_span::attr_value_lossy(e, "w:val")
                            }
                            "w:basedOn" => {
                                self.cur_node.based_on = wordx_span::attr_value_lossy(e, "w:val")
                            }
                            _ => {}
                        }
                    } else if self.in_style_tabs && self.style_depth == 3 && qname == "w:tab" {
                        Self::record_tab(e, &mut self.cur_node);
                    } else if self.in_style_rpr && self.style_depth == 2 && qname == "w:rFonts" {
                        Self::record_rfonts(
                            e,
                            &mut self.cur_node.font_ascii,
                            &mut self.cur_node.font_hansi,
                            &mut self.cur_node.font_east_asia,
                            &mut self.cur_node.font_cs,
                        );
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
                if matches!(qname, "w:pPrChange" | "w:rPrChange") {
                    self.pr_change_depth = self.pr_change_depth.saturating_sub(1);
                    if self.in_style {
                        self.style_depth = self.style_depth.saturating_sub(1);
                    }
                    return;
                }
                if self.pr_change_depth > 0 {
                    if self.in_style {
                        self.style_depth = self.style_depth.saturating_sub(1);
                    }
                    return;
                }
                if self.in_doc_defaults {
                    match qname {
                        "w:rPr" => self.in_default_rpr = false,
                        "w:rPrDefault" => self.in_rpr_default = false,
                        "w:docDefaults" => self.in_doc_defaults = false,
                        _ => {}
                    }
                } else if self.in_style {
                    match qname {
                        "w:tabs" if self.in_style_tabs => self.in_style_tabs = false,
                        "w:pPr" if self.style_depth == 2 => {
                            self.in_style_ppr = false;
                            self.in_style_tabs = false;
                        }
                        "w:rPr" if self.style_depth == 2 => self.in_style_rpr = false,
                        _ => {}
                    }
                    self.style_depth = self.style_depth.saturating_sub(1);
                    if self.style_depth == 0 {
                        self.in_style = false;
                        if self.cur_is_para && !self.cur_id.is_empty() {
                            self.cat.styles.insert(
                                std::mem::take(&mut self.cur_id),
                                std::mem::take(&mut self.cur_node),
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn finish(self) -> TocStylesCatalog {
        self.cat
    }
}

/// Single-pass parsed cache of `word/styles.xml` shared across all lint rules
/// (`FONT_PLATFORM_DRIFT`, `FONT_MOJIBAKE`, `FONT001`/`FONT002`, `W005`, nomenclature,
/// `PAG001`/`PAG002`, format/numbering/layout rules, and `TOC_STYLE_DRIFT`).
#[derive(Default)]
pub struct StylesLintCache {
    pub(super) font_acc: BTreeMap<String, FontAccum>,
    pub(super) used_rfonts: BTreeSet<String>,
    pub(super) mojibake: BTreeMap<String, MojibakeAccum>,
    pub(super) pagination: StylesPaginationInfo,
    pub(super) runtime_catalog: Option<crate::styles::StylesRuntimeCatalog>,
    pub(super) bordered_table_styles: BTreeSet<String>,
    pub(super) toc_catalog: TocStylesCatalog,
    pub(super) has_styles_xml: bool,
}

impl StylesLintCache {
    /// Parses optional `word/styles.xml` in a single `quick_xml::Reader` pass.
    pub fn parse(styles_xml: Option<&str>) -> Self {
        let Some(sxml) = styles_xml else {
            return Self::default();
        };
        record_styles_xml_scan();

        let mut font_acc = BTreeMap::new();
        let mut used_rfonts = BTreeSet::new();
        let mut mojibake = BTreeMap::new();
        let mut rt_scanner = crate::styles::StylesRuntimeCatalogScanner::new();
        let mut pag_scanner = StylesPaginationScanner::default();
        let mut tbl_scanner = BorderedTableStylesScanner::default();
        let mut toc_scanner = TocStylesScanner::default();

        let mut reader = Reader::from_str(sxml);
        reader.config_mut().trim_text(false);

        let mut fallback_depth = 0usize;
        let mut pr_change_depth = 0usize;
        let mut rt_xml_ok = true;

        let record_rfonts_all =
            |e: &BytesStart<'_>,
             is_w_rfonts: bool,
             font_acc: &mut BTreeMap<String, FontAccum>,
             used_rfonts: &mut BTreeSet<String>,
             mojibake: &mut BTreeMap<String, MojibakeAccum>| {
                let slots = extract_rfonts_slots(e);
                if slots.is_empty() {
                    return;
                }
                for (slot_name, val) in &slots {
                    used_rfonts.insert(val.clone());
                    if is_w_rfonts && let Some(suggested) = detect_mojibake_font(val) {
                        let entry = mojibake
                            .entry(val.clone())
                            .or_insert_with(|| MojibakeAccum {
                                suggested,
                                occurrences: 0,
                                first_para_idx: None,
                                first_snippet: format!(r#"w:{slot_name}="{val}""#),
                            });
                        entry.occurrences += 1;
                    }
                }
                if is_w_rfonts {
                    commit_rfonts_slots(slots, None, font_acc);
                }
            };

        loop {
            match reader.read_event() {
                Ok(Event::Eof) => break,
                Err(_) => {
                    rt_xml_ok = false;
                    break;
                }
                Ok(ev) => {
                    rt_scanner.on_event(&ev);
                    pag_scanner.on_event(&ev);
                    tbl_scanner.on_event(&ev);
                    toc_scanner.on_event(&ev);

                    match &ev {
                        Event::Start(e) => {
                            let qn = e.name();
                            let qname = qn.as_ref();
                            if qname == "mc:Fallback" {
                                fallback_depth += 1;
                            } else if fallback_depth == 0 {
                                let ln = qname.rsplit_once(':').map_or(qname, |(_, tail)| tail);
                                if matches!(ln, "pPrChange" | "rPrChange") {
                                    pr_change_depth += 1;
                                } else if pr_change_depth == 0 && ln == "rFonts" {
                                    record_rfonts_all(
                                        e,
                                        qname == "w:rFonts",
                                        &mut font_acc,
                                        &mut used_rfonts,
                                        &mut mojibake,
                                    );
                                }
                            }
                        }
                        Event::Empty(e) if fallback_depth == 0 && pr_change_depth == 0 => {
                            let qn = e.name();
                            let qname = qn.as_ref();
                            let ln = qname.rsplit_once(':').map_or(qname, |(_, tail)| tail);
                            if ln == "rFonts" {
                                record_rfonts_all(
                                    e,
                                    qname == "w:rFonts",
                                    &mut font_acc,
                                    &mut used_rfonts,
                                    &mut mojibake,
                                );
                            }
                        }
                        Event::End(e) => {
                            let qn = e.name();
                            let qname = qn.as_ref();
                            if qname == "mc:Fallback" {
                                fallback_depth = fallback_depth.saturating_sub(1);
                            } else if fallback_depth == 0 {
                                let ln = qname.rsplit_once(':').map_or(qname, |(_, tail)| tail);
                                if matches!(ln, "pPrChange" | "rPrChange") {
                                    pr_change_depth = pr_change_depth.saturating_sub(1);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        Self {
            font_acc,
            used_rfonts,
            mojibake,
            pagination: pag_scanner.finish(),
            runtime_catalog: rt_xml_ok.then(|| rt_scanner.finish()),
            bordered_table_styles: tbl_scanner.finish(),
            toc_catalog: toc_scanner.finish(),
            has_styles_xml: true,
        }
    }
}
