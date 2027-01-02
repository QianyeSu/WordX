use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, EditableCluster, PatchSet, decode_general_ref, escape_xml_text,
    extract_editable_clusters_with_context, extract_para_style_template,
    inject_ppr_revision_marker, space_preserve_attr, verify_well_formed_xml,
};

use crate::edit::{
    ParaSelector, resolve_paragraph, strip_heading_layout_props, strip_xml_children_by,
};
use crate::{ReviewError, TrackChangeBuilder};

/// Options controlling [`edit_split_paragraph`].
#[derive(Debug, Clone)]
pub struct SplitParaOptions {
    /// Editable substring anchor within the target paragraph (mutually exclusive with `char_offset`).
    pub anchor: Option<String>,
    /// 1-based match occurrence when `anchor` appears multiple times in editable runs.
    pub occurrence: Option<usize>,
    /// When using `anchor`, split immediately before the matched anchor instead of immediately after.
    pub before: bool,
    /// 0-based Unicode scalar offset into the paragraph's `final_text` (mutually exclusive with `anchor`).
    pub char_offset: Option<usize>,
    /// Emit `<w:pPr><w:rPr><w:ins .../></w:rPr></w:pPr>` on the first paragraph when `true`.
    pub track_changes: bool,
    /// Author name recorded on Track Changes markers.
    pub author: String,
    /// Optional ISO-8601 timestamp for Track Changes markers (defaults to current UTC time).
    pub date_iso: Option<String>,
    /// Keep heading `<w:pStyle>`, `<w:keepNext/>`, and `<w:outlineLvl>` on the second paragraph.
    pub preserve_heading_props: bool,
}

impl Default for SplitParaOptions {
    fn default() -> Self {
        Self {
            anchor: None,
            occurrence: None,
            before: false,
            char_offset: None,
            track_changes: false,
            author: "wordx".to_string(),
            date_iso: None,
            preserve_heading_props: false,
        }
    }
}

impl SplitParaOptions {
    pub fn resolved_date(&self) -> String {
        self.date_iso
            .clone()
            .unwrap_or_else(crate::time_util::utc_now_iso8601)
    }
}

/// Summary returned after splitting a paragraph into two paragraphs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitParaReport {
    pub action: String,
    pub para_idx: usize,
    pub new_para_idx: usize,
    pub track_changes: bool,
    pub first_para_text: String,
    pub second_para_text: String,
}

#[derive(Debug, Clone)]
struct ProtectedRegion {
    rel_span: ByteSpan,
    kind: &'static str,
    text: String,
}

#[derive(Debug, Clone)]
struct PairedBookmark {
    start_rel: usize,
    start_end_rel: usize,
    end_rel: usize,
    end_end_rel: usize,
}

#[derive(Debug, Clone)]
enum CharSlot {
    /// Character belongs to a normal editable `<w:r>` `<w:t>` at `byte_in_run_text`.
    Editable {
        run_rel_span: ByteSpan,
        run_open_tag: String,
        rpr_xml: Option<String>,
        run_text: String,
        byte_in_run_text: usize,
        ins_wrapper: Option<(ByteSpan, String)>,
    },
    /// Character is an atomic editable element inside a `<w:r>` (e.g. `<w:tab/>`, `<w:br/>`, `<w:noBreakHyphen/>`, `<w:sym/>`).
    AtomicEditable {
        run_rel_span: ByteSpan,
        ins_wrapper: Option<(ByteSpan, String)>,
    },
    /// Character lies inside a protected element (`field`, `sdt`, `math`, `hyperlink`, `drawing`, `deletion`, `alternate_content`).
    Protected { kind: &'static str },
}

#[derive(Debug)]
struct ParaScan {
    open_tag: String,
    content_start: usize,
    close_start: usize,
    raw_ppr: Option<String>,
    protected_regions: Vec<ProtectedRegion>,
    bookmarks: Vec<PairedBookmark>,
    char_slots: Vec<CharSlot>,
}

enum SplitLocation {
    Boundary {
        rel_offset: usize,
        ins_wrapper: Option<(ByteSpan, String)>,
    },
    MidRun {
        run_rel_span: ByteSpan,
        run_open_tag: String,
        rpr_xml: Option<String>,
        text: String,
        split_byte_in_text: usize,
        ins_wrapper: Option<(ByteSpan, String)>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProtectedTopKind {
    SimpleField,
    Sdt,
    Math,
    Hyperlink,
    Drawing,
    Deletion,
    MoveTo,
    SmartTag,
    CustomXml,
    AlternateContent,
}

impl ProtectedTopKind {
    fn label(self) -> &'static str {
        match self {
            Self::SimpleField => "field",
            Self::Sdt => "sdt",
            Self::Math => "math",
            Self::Hyperlink => "hyperlink",
            Self::Drawing => "drawing",
            Self::Deletion => "deletion",
            Self::MoveTo => "moveTo",
            Self::SmartTag => "smartTag",
            Self::CustomXml => "customXml",
            Self::AlternateContent => "alternate_content",
        }
    }
}

fn attr_str(e: &BytesStart<'_>, name: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.as_ref() == name)
        .map(|a| a.value.to_string())
}

fn decode_w_sym_elem(e: &BytesStart<'_>) -> Option<char> {
    let mut hex_code = None;
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == "w:char" {
            hex_code = Some(attr.value.to_string());
        }
    }
    let code_str = hex_code?;
    let trimmed = code_str
        .trim()
        .trim_start_matches("0x")
        .trim_start_matches("0X");
    let code = u32::from_str_radix(trimmed, 16).ok()?;
    if (0xF020..=0xF0FF).contains(&code) {
        char::from_u32(code - 0xF000)
    } else {
        char::from_u32(code)
    }
}

fn is_sect_pr_elem(e: &BytesStart<'_>) -> bool {
    e.name().as_ref() == "w:sectPr"
}

fn strip_sect_pr_from_ppr(ppr_xml: &str) -> String {
    strip_xml_children_by(ppr_xml, "w:pPr", is_sect_pr_elem, true).unwrap_or_default()
}

/// Strips `w14:paraId` and `w14:textId` attributes from a `<w:p ...>` open tag.
fn strip_para_ids_from_open_tag(open_tag: &str) -> String {
    let trimmed = open_tag.trim_end();
    let wrapped = if trimmed.ends_with("/>") {
        trimmed.to_string()
    } else {
        format!("{open_tag}</w:p>")
    };
    let mut reader = Reader::from_str(&wrapped);
    reader.config_mut().trim_text(false);
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) if e.name().as_ref() == "w:p" => {
                let mut out = String::from("<w:p");
                for attr in e.attributes().flatten() {
                    let key = attr.key.as_ref();
                    let local = attr.key.local_name();
                    if key == "w14:paraId"
                        || key == "w14:textId"
                        || local.as_ref() == "paraId"
                        || local.as_ref() == "textId"
                    {
                        continue;
                    }
                    let val = wordx_span::decode_attr_value(&attr)
                        .unwrap_or_else(|_| std::borrow::Cow::Borrowed(attr.value.as_ref()));
                    out.push(' ');
                    out.push_str(key);
                    out.push_str(r#"=""#);
                    out.push_str(&wordx_span::escape_xml_attr(&val));
                    out.push('"');
                }
                out.push('>');
                return out;
            }
            Ok(Event::Eof) | Err(_) => return "<w:p>".to_string(),
            _ => {}
        }
    }
}

/// Injects `<w:ins .../>` into the top-level `<w:pPr><w:rPr>` cleanly even if `<w:pPrChange>` exists.
fn inject_first_para_ins_marker(
    ppr_xml: &str,
    rev_id: u64,
    author: &str,
    date_iso: &str,
) -> String {
    inject_ppr_revision_marker(ppr_xml, "ins", rev_id, author, date_iso)
}

fn scan_paragraph_structure(para_xml: &str) -> Result<ParaScan, ReviewError> {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut open_tag = String::new();
    let mut content_start = 0usize;
    let mut close_start = para_xml.len();
    let mut raw_ppr: Option<String> = None;

    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut ppr_start = 0usize;
    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;

    // Active `<w:ins>` stack at `p_depth == 1` outside protected elements: `(rel_start, open_tag)`
    let mut ins_stack: Vec<(usize, String)> = Vec::new();
    let mut closed_ins_spans: Vec<(usize, ByteSpan, String)> = Vec::new();

    struct ActiveProtected {
        rel_start: usize,
        kind: ProtectedTopKind,
        tag_name: &'static str,
        nesting: usize,
        text: String,
    }
    let mut prot_stack: Vec<ActiveProtected> = Vec::new();
    let mut complex_fld_stack: Vec<(usize, String)> = Vec::new();

    struct ActiveRunScan {
        rel_start: usize,
        open_tag: String,
        rpr_start: Option<usize>,
        rpr_xml: Option<String>,
        in_rpr: bool,
        in_wt: bool,
        wt_count: usize,
        has_non_wt_content: bool,
        unsafe_kind: Option<&'static str>,
        fld_begin: bool,
        fld_end: bool,
        run_text: String,
    }
    let mut active_run: Option<ActiveRunScan> = None;

    let mut protected_regions: Vec<ProtectedRegion> = Vec::new();
    let mut open_bookmarks: Vec<(String, usize, usize)> = Vec::new();
    let mut bookmarks: Vec<PairedBookmark> = Vec::new();
    let mut char_slots: Vec<CharSlot> = Vec::new();

    let mut pending_run_chars: Vec<usize> = Vec::new();
    let mut pending_atomic_slots: Vec<usize> = Vec::new();
    let mut run_ins_backfills: Vec<(usize, Vec<usize>)> = Vec::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                let qname = qn.as_ref();

                if qname == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }

                if p_depth == 0 && qname == "w:p" {
                    p_depth = 1;
                    open_tag = para_xml[ev_start..ev_end].to_string();
                    content_start = ev_end;
                    continue;
                }

                if qname == "w:p" {
                    p_depth += 1;
                }

                if p_depth == 1 && ppr_depth == 0 && qname == "w:pPr" && prot_stack.is_empty() {
                    ppr_depth = 1;
                    ppr_start = ev_start;
                    continue;
                }
                if ppr_depth > 0 {
                    if qname == "w:pPr" {
                        ppr_depth += 1;
                    }
                    continue;
                }

                if let Some(top) = prot_stack.last_mut() {
                    if qname == top.tag_name {
                        top.nesting += 1;
                    }
                    if qname == "w:del" {
                        del_depth += 1;
                    }
                }

                let new_prot = if p_depth == 1 && prot_stack.is_empty() {
                    match qname {
                        "w:fldSimple" => Some((ProtectedTopKind::SimpleField, "w:fldSimple")),
                        "w:sdt" => Some((ProtectedTopKind::Sdt, "w:sdt")),
                        "m:oMath" => Some((ProtectedTopKind::Math, "m:oMath")),
                        "m:oMathPara" => Some((ProtectedTopKind::Math, "m:oMathPara")),
                        "w:hyperlink" => Some((ProtectedTopKind::Hyperlink, "w:hyperlink")),
                        "w:drawing" => Some((ProtectedTopKind::Drawing, "w:drawing")),
                        "w:pict" => Some((ProtectedTopKind::Drawing, "w:pict")),
                        "w:object" => Some((ProtectedTopKind::Drawing, "w:object")),
                        "w:del" => Some((ProtectedTopKind::Deletion, "w:del")),
                        "w:moveFrom" => Some((ProtectedTopKind::Deletion, "w:moveFrom")),
                        "w:moveTo" => Some((ProtectedTopKind::MoveTo, "w:moveTo")),
                        "w:smartTag" => Some((ProtectedTopKind::SmartTag, "w:smartTag")),
                        "w:customXml" => Some((ProtectedTopKind::CustomXml, "w:customXml")),
                        "mc:AlternateContent" => {
                            Some((ProtectedTopKind::AlternateContent, "mc:AlternateContent"))
                        }
                        _ => None,
                    }
                } else {
                    None
                };

                if let Some((kind, tag_name)) = new_prot {
                    if kind == ProtectedTopKind::Deletion {
                        del_depth += 1;
                    }
                    let rel_start = if kind == ProtectedTopKind::Drawing {
                        active_run.as_ref().map_or(ev_start, |r| r.rel_start)
                    } else {
                        ev_start
                    };
                    if let Some(r) = active_run.as_mut() {
                        r.has_non_wt_content = true;
                        r.unsafe_kind.get_or_insert(kind.label());
                    }
                    prot_stack.push(ActiveProtected {
                        rel_start,
                        kind,
                        tag_name,
                        nesting: 1,
                        text: String::new(),
                    });
                    continue;
                }

                if p_depth == 1 && prot_stack.is_empty() && qname == "w:ins" {
                    ins_stack.push((ev_start, para_xml[ev_start..ev_end].to_string()));
                    continue;
                }

                if qname == "w:r" && p_depth == 1 {
                    pending_run_chars.clear();
                    pending_atomic_slots.clear();
                    active_run = Some(ActiveRunScan {
                        rel_start: ev_start,
                        open_tag: para_xml[ev_start..ev_end].to_string(),
                        rpr_start: None,
                        rpr_xml: None,
                        in_rpr: false,
                        in_wt: false,
                        wt_count: 0,
                        has_non_wt_content: false,
                        unsafe_kind: None,
                        fld_begin: false,
                        fld_end: false,
                        run_text: String::new(),
                    });
                } else if let Some(r) = active_run.as_mut()
                    && p_depth == 1
                {
                    match qname {
                        "w:rPr" if !r.in_rpr => {
                            r.rpr_start = Some(ev_start);
                            r.in_rpr = true;
                        }
                        "w:t" if !r.in_rpr => {
                            r.wt_count += 1;
                            r.in_wt = true;
                        }
                        "w:fldChar" if !r.in_rpr => {
                            r.has_non_wt_content = true;
                            r.unsafe_kind.get_or_insert("field");
                            if let Some(ft) = attr_str(e, "w:fldCharType") {
                                if ft == "begin" {
                                    r.fld_begin = true;
                                } else if ft == "end" {
                                    r.fld_end = true;
                                }
                            }
                        }
                        "w:instrText"
                        | "w:delText"
                        | "w:tab"
                        | "w:br"
                        | "w:cr"
                        | "w:noBreakHyphen"
                        | "w:softHyphen"
                        | "w:sym"
                        | "w:commentReference"
                        | "w:footnoteReference"
                        | "w:endnoteReference"
                            if !r.in_rpr =>
                        {
                            r.has_non_wt_content = true;
                        }
                        _ => {}
                    }
                } else if qname == "w:bookmarkStart"
                    && p_depth == 1
                    && prot_stack.is_empty()
                    && let Some(id) = attr_str(e, "w:id")
                {
                    open_bookmarks.push((id, ev_start, ev_end));
                } else if qname == "w:bookmarkEnd"
                    && p_depth == 1
                    && prot_stack.is_empty()
                    && let Some(id) = attr_str(e, "w:id")
                    && let Some(pos) = open_bookmarks.iter().rposition(|b| b.0 == id)
                {
                    let (_, start_rel, start_end_rel) = open_bookmarks.remove(pos);
                    bookmarks.push(PairedBookmark {
                        start_rel,
                        start_end_rel,
                        end_rel: ev_start,
                        end_end_rel: ev_end,
                    });
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || ppr_depth > 0 {
                    continue;
                }
                let qn = e.name();
                let qname = qn.as_ref();

                if p_depth == 1 && qname == "w:pPr" && prot_stack.is_empty() {
                    raw_ppr = Some(para_xml[ev_start..ev_end].to_string());
                    content_start = ev_end;
                    continue;
                }

                if p_depth == 1 && prot_stack.is_empty() {
                    match qname {
                        "w:fldSimple"
                        | "w:sdt"
                        | "m:oMath"
                        | "m:oMathPara"
                        | "w:hyperlink"
                        | "w:del"
                        | "w:moveFrom"
                        | "w:moveTo"
                        | "w:smartTag"
                        | "w:customXml"
                        | "mc:AlternateContent" => {
                            let kind = match qname {
                                "w:fldSimple" => "field",
                                "w:sdt" => "sdt",
                                "m:oMath" | "m:oMathPara" => "math",
                                "w:hyperlink" => "hyperlink",
                                "w:del" | "w:moveFrom" => "deletion",
                                "w:moveTo" => "moveTo",
                                "w:smartTag" => "smartTag",
                                "w:customXml" => "customXml",
                                _ => "alternate_content",
                            };
                            protected_regions.push(ProtectedRegion {
                                rel_span: ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                kind,
                                text: String::new(),
                            });
                            continue;
                        }
                        "w:drawing" | "w:pict" | "w:object" => {
                            let rel_start = active_run.as_ref().map_or(ev_start, |r| r.rel_start);
                            if let Some(r) = active_run.as_mut() {
                                r.has_non_wt_content = true;
                                r.unsafe_kind.get_or_insert("drawing");
                            } else {
                                protected_regions.push(ProtectedRegion {
                                    rel_span: ByteSpan {
                                        start: rel_start,
                                        end: ev_end,
                                    },
                                    kind: "drawing",
                                    text: String::new(),
                                });
                            }
                            continue;
                        }
                        "w:bookmarkStart" => {
                            if let Some(id) = attr_str(e, "w:id") {
                                open_bookmarks.push((id, ev_start, ev_end));
                            }
                            continue;
                        }
                        "w:bookmarkEnd" => {
                            if let Some(id) = attr_str(e, "w:id")
                                && let Some(pos) = open_bookmarks.iter().rposition(|b| b.0 == id)
                            {
                                let (_, start_rel, start_end_rel) = open_bookmarks.remove(pos);
                                bookmarks.push(PairedBookmark {
                                    start_rel,
                                    start_end_rel,
                                    end_rel: ev_start,
                                    end_end_rel: ev_end,
                                });
                            }
                            continue;
                        }
                        _ => {}
                    }
                }

                if let Some(r) = active_run.as_mut()
                    && p_depth == 1
                {
                    match qname {
                        "w:rPr" if !r.in_rpr => {
                            r.rpr_xml = Some(para_xml[ev_start..ev_end].to_string());
                        }
                        "w:t" if !r.in_rpr => {
                            r.wt_count += 1;
                        }
                        "w:fldChar" if !r.in_rpr => {
                            r.has_non_wt_content = true;
                            r.unsafe_kind.get_or_insert("field");
                            if let Some(ft) = attr_str(e, "w:fldCharType") {
                                if ft == "begin" {
                                    r.fld_begin = true;
                                } else if ft == "end" {
                                    r.fld_end = true;
                                }
                            }
                        }
                        "w:tab" | "w:br" | "w:cr" | "w:noBreakHyphen" | "w:sym" if !r.in_rpr => {
                            r.has_non_wt_content = true;
                            let adds_char = match qname {
                                "w:sym" => decode_w_sym_elem(e).is_some(),
                                _ => true,
                            };
                            if adds_char && del_depth == 0 {
                                if let Some(top) = prot_stack.last() {
                                    char_slots.push(CharSlot::Protected {
                                        kind: top.kind.label(),
                                    });
                                } else if !complex_fld_stack.is_empty() {
                                    char_slots.push(CharSlot::Protected { kind: "field" });
                                } else {
                                    let slot_idx = char_slots.len();
                                    char_slots.push(CharSlot::AtomicEditable {
                                        run_rel_span: ByteSpan { start: 0, end: 0 },
                                        ins_wrapper: None,
                                    });
                                    pending_atomic_slots.push(slot_idx);
                                }
                            }
                        }
                        "w:drawing" | "w:pict" | "w:object" => {
                            r.has_non_wt_content = true;
                            r.unsafe_kind.get_or_insert("drawing");
                        }
                        "w:softHyphen"
                        | "w:commentReference"
                        | "w:footnoteReference"
                        | "w:endnoteReference"
                            if !r.in_rpr =>
                        {
                            r.has_non_wt_content = true;
                        }
                        _ => {}
                    }
                }
            }
            Event::Text(_) | Event::GeneralRef(_) => {
                if fallback_depth > 0 || ppr_depth > 0 {
                    continue;
                }
                let decoded = match &ev {
                    Event::Text(t) => t.xml10_content().to_string(),
                    Event::GeneralRef(g) => decode_general_ref(g)
                        .map_err(|err| ReviewError::Xml(err.to_string()))?
                        .into_owned(),
                    _ => unreachable!(),
                };
                if let Some(top) = prot_stack.last_mut() {
                    top.text.push_str(&decoded);
                }
                if let Some((_, fld_txt)) = complex_fld_stack.last_mut() {
                    fld_txt.push_str(&decoded);
                }
                if let Some(r) = active_run.as_mut()
                    && p_depth == 1
                    && r.in_wt
                    && del_depth == 0
                {
                    if let Some(top) = prot_stack.last() {
                        for _ in decoded.chars() {
                            char_slots.push(CharSlot::Protected {
                                kind: top.kind.label(),
                            });
                        }
                    } else if !complex_fld_stack.is_empty() {
                        for _ in decoded.chars() {
                            char_slots.push(CharSlot::Protected { kind: "field" });
                        }
                    } else {
                        for ch in decoded.chars() {
                            let byte_off = r.run_text.len();
                            r.run_text.push(ch);
                            let slot_idx = char_slots.len();
                            char_slots.push(CharSlot::Editable {
                                run_rel_span: ByteSpan { start: 0, end: 0 },
                                run_open_tag: String::new(),
                                rpr_xml: None,
                                run_text: String::new(),
                                byte_in_run_text: byte_off,
                                ins_wrapper: None,
                            });
                            pending_run_chars.push(slot_idx);
                        }
                    }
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

                if ppr_depth > 0 {
                    if qname == "w:pPr" {
                        ppr_depth -= 1;
                        if ppr_depth == 0 {
                            raw_ppr = Some(para_xml[ppr_start..ev_end].to_string());
                            content_start = ev_end;
                        }
                    }
                    continue;
                }

                if qname == "w:p" {
                    if p_depth == 1 {
                        close_start = ev_start;
                        break;
                    }
                    p_depth = p_depth.saturating_sub(1);
                    continue;
                }

                if qname == "w:r"
                    && p_depth == 1
                    && let Some(r) = active_run.take()
                {
                    let run_span = ByteSpan {
                        start: r.rel_start,
                        end: ev_end,
                    };
                    if r.fld_begin {
                        complex_fld_stack.push((r.rel_start, String::new()));
                    } else if r.fld_end {
                        if let Some((f_start, f_text)) = complex_fld_stack.pop() {
                            protected_regions.push(ProtectedRegion {
                                rel_span: ByteSpan {
                                    start: f_start,
                                    end: ev_end,
                                },
                                kind: "field",
                                text: f_text,
                            });
                        } else {
                            protected_regions.push(ProtectedRegion {
                                rel_span: ByteSpan {
                                    start: content_start,
                                    end: ev_end,
                                },
                                kind: "field",
                                text: String::new(),
                            });
                        }
                    }

                    let mut finalized_slots: Vec<usize> = Vec::new();
                    if !pending_run_chars.is_empty() {
                        if let Some(kind) = r.unsafe_kind {
                            for idx in &pending_run_chars {
                                char_slots[*idx] = CharSlot::Protected { kind };
                            }
                        } else if r.has_non_wt_content || r.wt_count > 1 {
                            for idx in &pending_run_chars {
                                char_slots[*idx] = CharSlot::AtomicEditable {
                                    run_rel_span: run_span,
                                    ins_wrapper: None,
                                };
                                finalized_slots.push(*idx);
                            }
                        } else {
                            for idx in &pending_run_chars {
                                if let Some(CharSlot::Editable {
                                    run_rel_span,
                                    run_open_tag,
                                    rpr_xml,
                                    run_text,
                                    ..
                                }) = char_slots.get_mut(*idx)
                                {
                                    *run_rel_span = run_span;
                                    *run_open_tag = r.open_tag.clone();
                                    *rpr_xml = r.rpr_xml.clone();
                                    *run_text = r.run_text.clone();
                                }
                                finalized_slots.push(*idx);
                            }
                        }
                        pending_run_chars.clear();
                    }
                    if !pending_atomic_slots.is_empty() {
                        for idx in &pending_atomic_slots {
                            if let Some(kind) = r.unsafe_kind {
                                char_slots[*idx] = CharSlot::Protected { kind };
                            } else if let Some(CharSlot::AtomicEditable { run_rel_span, .. }) =
                                char_slots.get_mut(*idx)
                            {
                                *run_rel_span = run_span;
                                finalized_slots.push(*idx);
                            }
                        }
                        pending_atomic_slots.clear();
                    }
                    if !finalized_slots.is_empty()
                        && let Some((ins_start, _)) = ins_stack.last()
                    {
                        run_ins_backfills.push((*ins_start, finalized_slots));
                    }
                } else if let Some(r) = active_run.as_mut()
                    && p_depth == 1
                {
                    match qname {
                        "w:rPr" if r.in_rpr => {
                            r.in_rpr = false;
                            if let Some(rs) = r.rpr_start {
                                r.rpr_xml = Some(para_xml[rs..ev_end].to_string());
                            }
                        }
                        "w:t" => r.in_wt = false,
                        _ => {}
                    }
                }

                if let Some(top) = prot_stack.last_mut() {
                    if qname == top.tag_name {
                        top.nesting -= 1;
                        if top.nesting == 0 {
                            if let Some(finished) = prot_stack.pop() {
                                if finished.kind == ProtectedTopKind::Deletion {
                                    del_depth = del_depth.saturating_sub(1);
                                }
                                protected_regions.push(ProtectedRegion {
                                    rel_span: ByteSpan {
                                        start: finished.rel_start,
                                        end: ev_end,
                                    },
                                    kind: finished.kind.label(),
                                    text: finished.text,
                                });
                            }
                            continue;
                        }
                    }
                    if qname == "w:del" {
                        del_depth = del_depth.saturating_sub(1);
                    }
                }

                if p_depth == 1
                    && prot_stack.is_empty()
                    && qname == "w:ins"
                    && let Some((ins_start, ins_open_tag)) = ins_stack.pop()
                {
                    closed_ins_spans.push((
                        ins_start,
                        ByteSpan {
                            start: ins_start,
                            end: ev_end,
                        },
                        ins_open_tag,
                    ));
                }
            }
            _ => {}
        }
    }

    while let Some((f_start, f_text)) = complex_fld_stack.pop() {
        protected_regions.push(ProtectedRegion {
            rel_span: ByteSpan {
                start: f_start,
                end: close_start,
            },
            kind: "field",
            text: f_text,
        });
    }

    for (ins_start_marker, slot_indices) in run_ins_backfills {
        if let Some((_, full_span, full_open_tag)) = closed_ins_spans
            .iter()
            .find(|(s, _, _)| *s == ins_start_marker)
        {
            let info = Some((*full_span, full_open_tag.clone()));
            for idx in slot_indices {
                match char_slots.get_mut(idx) {
                    Some(CharSlot::Editable { ins_wrapper, .. })
                    | Some(CharSlot::AtomicEditable { ins_wrapper, .. }) => {
                        *ins_wrapper = info.clone();
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(ParaScan {
        open_tag,
        content_start,
        close_start,
        raw_ppr,
        protected_regions,
        bookmarks,
        char_slots,
    })
}

fn contains_xml_elements(fragment: &str) -> bool {
    fragment.contains('<')
}

struct AnchorResolveCtx<'a> {
    doc_xml: &'a str,
    para_base: usize,
    para_idx: usize,
    para_final_text: &'a str,
    para_original_text: &'a str,
    incoming_cf: &'a [bool],
    scan: &'a ParaScan,
}

fn resolve_anchor_split(
    ctx: &AnchorResolveCtx<'_>,
    needle: &str,
    occurrence: Option<usize>,
    before: bool,
) -> Result<SplitLocation, ReviewError> {
    let para_end = ctx.para_base + ctx.scan.close_start + "</w:p>".len();
    let para_span = ByteSpan {
        start: ctx.para_base,
        end: para_end,
    };
    let clusters: Vec<EditableCluster> =
        extract_editable_clusters_with_context(ctx.doc_xml, para_span, false, ctx.incoming_cf)?;

    let editable_clusters: Vec<&EditableCluster> = clusters
        .iter()
        .filter(|c| {
            let (Some(first), Some(last)) = (c.runs.first(), c.runs.last()) else {
                return false;
            };
            let rel_start = first.run_span.start.saturating_sub(ctx.para_base);
            let rel_end = last.run_span.end.saturating_sub(ctx.para_base);
            !ctx.scan
                .protected_regions
                .iter()
                .any(|p| rel_start < p.rel_span.end && rel_end > p.rel_span.start)
        })
        .collect();

    struct AnchorHit<'a> {
        cluster: &'a EditableCluster,
        split_byte_in_cluster: usize,
    }
    let mut hits: Vec<AnchorHit<'_>> = Vec::new();
    for cluster in &editable_clusters {
        let hay = &cluster.combined_text;
        let mut search_from = 0usize;
        while let Some(rel) = hay[search_from..].find(needle) {
            let m_start = search_from + rel;
            let m_end = m_start + needle.len();
            hits.push(AnchorHit {
                cluster,
                split_byte_in_cluster: if before { m_start } else { m_end },
            });
            search_from = m_end;
        }
    }

    if hits.is_empty() {
        for p in &ctx.scan.protected_regions {
            if p.text.contains(needle) {
                return Err(ReviewError::Edit(format!(
                    "cannot split inside or across protected {} element for anchor '{needle}'",
                    p.kind
                )));
            }
        }
        if ctx.para_final_text.contains(needle) || ctx.para_original_text.contains(needle) {
            let kind = ctx
                .scan
                .protected_regions
                .first()
                .map_or("protected", |p| p.kind);
            return Err(ReviewError::Edit(format!(
                "cannot split inside or across protected {kind} element for anchor '{needle}'"
            )));
        }
        return Err(ReviewError::Edit(format!(
            "anchor '{needle}' not found in paragraph p{}",
            ctx.para_idx
        )));
    }

    let chosen = match occurrence {
        Some(occ) => hits.get(occ - 1).ok_or_else(|| {
            ReviewError::Edit(format!(
                "occurrence {occ} out of range (found {} editable match(es) for '{needle}' in p{})",
                hits.len(),
                ctx.para_idx
            ))
        })?,
        None => {
            if hits.len() > 1 {
                return Err(ReviewError::Edit(format!(
                    "anchor '{needle}' matched {} times in p{}; specify occurrence (1..={})",
                    hits.len(),
                    ctx.para_idx,
                    hits.len()
                )));
            }
            &hits[0]
        }
    };

    let cluster = chosen.cluster;
    let offset = chosen.split_byte_in_cluster;
    let mut acc = 0usize;
    for run in &cluster.runs {
        let next = acc + run.text.len();
        let run_rel_start = run.run_span.start - ctx.para_base;
        let run_rel_end = run.run_span.end - ctx.para_base;
        let ins_wrapper = run.ins_wrapper.as_ref().map(|w| {
            (
                ByteSpan {
                    start: w.ins_span.start - ctx.para_base,
                    end: w.ins_span.end - ctx.para_base,
                },
                w.open_tag.clone(),
            )
        });
        if offset == acc {
            return Ok(SplitLocation::Boundary {
                rel_offset: run_rel_start,
                ins_wrapper,
            });
        }
        if offset > acc && offset < next {
            let run_slice = run.run_span.slice(ctx.doc_xml);
            let gt_pos = run_slice
                .find('>')
                .ok_or_else(|| ReviewError::Xml("malformed <w:r> open tag".to_string()))?;
            let run_open_tag = run_slice[..=gt_pos].to_string();
            return Ok(SplitLocation::MidRun {
                run_rel_span: ByteSpan {
                    start: run_rel_start,
                    end: run_rel_end,
                },
                run_open_tag,
                rpr_xml: run.rpr_xml.clone(),
                text: run.text.clone(),
                split_byte_in_text: offset - acc,
                ins_wrapper,
            });
        }
        if offset == next {
            return Ok(SplitLocation::Boundary {
                rel_offset: run_rel_end,
                ins_wrapper,
            });
        }
        acc = next;
    }

    Err(ReviewError::Edit(format!(
        "failed to map anchor '{needle}' inside paragraph p{}",
        ctx.para_idx
    )))
}

fn resolve_char_offset_split(
    para_idx: usize,
    scan: &ParaScan,
    char_offset: usize,
) -> Result<SplitLocation, ReviewError> {
    let total = scan.char_slots.len();
    if char_offset > total {
        return Err(ReviewError::Edit(format!(
            "char_offset {char_offset} out of range for paragraph p{para_idx} (length is {total} char(s))"
        )));
    }
    if total == 0 {
        return Ok(SplitLocation::Boundary {
            rel_offset: scan.content_start,
            ins_wrapper: None,
        });
    }
    if char_offset == 0 {
        return match &scan.char_slots[0] {
            CharSlot::Editable {
                run_rel_span,
                ins_wrapper,
                ..
            }
            | CharSlot::AtomicEditable {
                run_rel_span,
                ins_wrapper,
            } => Ok(SplitLocation::Boundary {
                rel_offset: run_rel_span.start,
                ins_wrapper: ins_wrapper.clone(),
            }),
            CharSlot::Protected { .. } => Ok(SplitLocation::Boundary {
                rel_offset: scan.content_start,
                ins_wrapper: None,
            }),
        };
    }
    if char_offset == total {
        return match &scan.char_slots[total - 1] {
            CharSlot::Editable {
                run_rel_span,
                ins_wrapper,
                ..
            }
            | CharSlot::AtomicEditable {
                run_rel_span,
                ins_wrapper,
            } => Ok(SplitLocation::Boundary {
                rel_offset: run_rel_span.end,
                ins_wrapper: ins_wrapper.clone(),
            }),
            CharSlot::Protected { .. } => Ok(SplitLocation::Boundary {
                rel_offset: scan.close_start,
                ins_wrapper: None,
            }),
        };
    }

    let left = &scan.char_slots[char_offset - 1];
    let right = &scan.char_slots[char_offset];

    if let (
        CharSlot::Editable {
            run_rel_span: l_span,
            run_open_tag,
            rpr_xml,
            run_text,
            ins_wrapper,
            ..
        },
        CharSlot::Editable {
            run_rel_span: r_span,
            byte_in_run_text,
            ..
        },
    ) = (left, right)
        && *l_span == *r_span
    {
        return Ok(SplitLocation::MidRun {
            run_rel_span: *l_span,
            run_open_tag: run_open_tag.clone(),
            rpr_xml: rpr_xml.clone(),
            text: run_text.clone(),
            split_byte_in_text: *byte_in_run_text,
            ins_wrapper: ins_wrapper.clone(),
        });
    }

    if let (CharSlot::Protected { kind: lk }, CharSlot::Protected { kind: rk }) = (left, right)
        && lk == rk
    {
        return Err(ReviewError::Edit(format!(
            "cannot split inside protected {lk} element at char_offset {char_offset}"
        )));
    }

    match (left, right) {
        (
            CharSlot::Editable {
                run_rel_span,
                ins_wrapper,
                ..
            }
            | CharSlot::AtomicEditable {
                run_rel_span,
                ins_wrapper,
            },
            _,
        ) => Ok(SplitLocation::Boundary {
            rel_offset: run_rel_span.end,
            ins_wrapper: ins_wrapper.clone(),
        }),
        (
            _,
            CharSlot::Editable {
                run_rel_span,
                ins_wrapper,
                ..
            }
            | CharSlot::AtomicEditable {
                run_rel_span,
                ins_wrapper,
            },
        ) => Ok(SplitLocation::Boundary {
            rel_offset: run_rel_span.start,
            ins_wrapper: ins_wrapper.clone(),
        }),
        (CharSlot::Protected { kind }, CharSlot::Protected { .. }) => Err(ReviewError::Edit(
            format!("cannot split between protected {kind} elements at char_offset {char_offset}"),
        )),
    }
}

fn snap_boundary_for_bookmarks(
    para_xml: &str,
    mut rel_offset: usize,
    scope_start: usize,
    scope_end: usize,
    bookmarks: &[PairedBookmark],
) -> usize {
    loop {
        let mut moved = false;
        for bm in bookmarks {
            if bm.start_rel >= scope_start
                && bm.start_end_rel <= rel_offset
                && bm.end_rel >= rel_offset
                && para_xml[bm.start_end_rel..rel_offset]
                    .bytes()
                    .all(|b| b.is_ascii_whitespace())
            {
                rel_offset = bm.start_rel;
                moved = true;
                break;
            }
        }
        if moved {
            continue;
        }
        for bm in bookmarks {
            if bm.end_end_rel <= scope_end
                && bm.end_rel >= rel_offset
                && bm.start_rel < rel_offset
                && para_xml[rel_offset..bm.end_rel]
                    .bytes()
                    .all(|b| b.is_ascii_whitespace())
            {
                rel_offset = bm.end_end_rel;
                moved = true;
                break;
            }
        }
        if !moved {
            break;
        }
    }
    rel_offset
}

fn build_wt_xml(text: &str) -> String {
    format!(
        r#"<w:t{}>{}</w:t>"#,
        space_preserve_attr(text),
        escape_xml_text(text)
    )
}

/// Splits a paragraph cleanly into two `<w:p>` paragraphs at an editable `anchor` or `char_offset`.
///
/// Refuses splits inside complex fields (`<w:fldChar>`, e.g. Zotero citations), `<w:fldSimple>`,
/// `<w:sdt>`, `<m:oMath>` / `<m:oMathPara>`, `<w:hyperlink>`, `<w:drawing>`, or `<w:del>`,
/// preserves `<w:rPr>` and `xml:space="preserve"` on mid-run splits, balances `<w:ins>` wrappers
/// when splitting inside an insertion, strips `w14:paraId` / `w14:textId` (and heading layout
/// props unless `preserve_heading_props` is set) on the new second paragraph, and optionally marks
/// the new paragraph break with Track Changes (`--track`).
pub fn edit_split_paragraph(
    doc_xml: &str,
    index: &DocumentIndex,
    selector: &ParaSelector,
    opts: &SplitParaOptions,
) -> Result<(String, SplitParaReport), ReviewError> {
    let para = resolve_paragraph(index, selector)?;

    match (&opts.anchor, opts.char_offset) {
        (Some(_), Some(_)) => {
            return Err(ReviewError::Edit(
                "specify either anchor or char_offset, not both".to_string(),
            ));
        }
        (None, None) => {
            return Err(ReviewError::Edit(
                "must specify either anchor or char_offset".to_string(),
            ));
        }
        (Some(a), None) => {
            if a.is_empty() {
                return Err(ReviewError::Edit(
                    "split anchor text cannot be empty".to_string(),
                ));
            }
            if opts.occurrence == Some(0) {
                return Err(ReviewError::Edit(
                    "occurrence must be >= 1 (1-based)".to_string(),
                ));
            }
        }
        (None, Some(_)) if opts.occurrence.is_some() => {
            return Err(ReviewError::Edit(
                "occurrence cannot be combined with char_offset".to_string(),
            ));
        }
        (None, Some(_)) => {}
    }

    let para_xml = para.span.slice(doc_xml);
    let is_self_closing = para_xml.trim_end().ends_with("/>") && !para_xml.contains("</w:p>");
    let normalized_para_owned: String;
    let effective_para_xml = if is_self_closing {
        let clean_open = para_xml.trim_end().trim_end_matches("/>");
        normalized_para_owned = format!("{clean_open}></w:p>");
        normalized_para_owned.as_str()
    } else {
        para_xml
    };

    let scan = scan_paragraph_structure(effective_para_xml)?;

    let split_loc = if let Some(needle) = opts.anchor.as_deref() {
        if is_self_closing {
            return Err(ReviewError::Edit(format!(
                "anchor '{needle}' not found in empty paragraph p{}",
                para.index
            )));
        }
        let ctx = AnchorResolveCtx {
            doc_xml,
            para_base: para.span.start,
            para_idx: para.index,
            para_final_text: &para.final_text,
            para_original_text: &para.original_text,
            incoming_cf: index.incoming_complex_fields(para.span.start),
            scan: &scan,
        };
        resolve_anchor_split(&ctx, needle, opts.occurrence, opts.before)?
    } else {
        let off = opts.char_offset.unwrap_or(0);
        resolve_char_offset_split(para.index, &scan, off)?
    };

    let base_first_ppr = scan
        .raw_ppr
        .as_deref()
        .map(strip_sect_pr_from_ppr)
        .unwrap_or_default();

    let date_iso = opts.resolved_date();
    let mut tb = TrackChangeBuilder::new(&opts.author, &date_iso, index.revision_stats.max_id);
    let first_ppr = if opts.track_changes {
        let rev_id = tb.alloc_id();
        inject_first_para_ins_marker(&base_first_ppr, rev_id, &opts.author, &date_iso)
    } else {
        base_first_ppr
    };

    let second_open_tag = strip_para_ids_from_open_tag(&scan.open_tag);
    let tpl = extract_para_style_template(effective_para_xml);
    let second_ppr = if opts.preserve_heading_props {
        tpl.p_pr_xml
    } else {
        strip_heading_layout_props(&tpl.p_pr_xml)
    };

    let (first_body, second_body) = match split_loc {
        SplitLocation::Boundary {
            mut rel_offset,
            mut ins_wrapper,
        } => {
            if let Some((ins_span, ref open_tag)) = ins_wrapper.clone() {
                let ins_inner_start = ins_span.start + open_tag.len();
                let ins_inner_end = ins_span.end - "</w:ins>".len();
                rel_offset = snap_boundary_for_bookmarks(
                    effective_para_xml,
                    rel_offset,
                    ins_inner_start,
                    ins_inner_end,
                    &scan.bookmarks,
                );
                if !contains_xml_elements(&effective_para_xml[ins_inner_start..rel_offset]) {
                    rel_offset = ins_span.start;
                    ins_wrapper = None;
                } else if !contains_xml_elements(&effective_para_xml[rel_offset..ins_inner_end]) {
                    rel_offset = ins_span.end;
                    ins_wrapper = None;
                }
            }

            if ins_wrapper.is_none() {
                rel_offset = snap_boundary_for_bookmarks(
                    effective_para_xml,
                    rel_offset,
                    scan.content_start,
                    scan.close_start,
                    &scan.bookmarks,
                );
            }

            for p in &scan.protected_regions {
                if rel_offset > p.rel_span.start && rel_offset < p.rel_span.end {
                    return Err(ReviewError::Edit(format!(
                        "cannot split inside protected {} element",
                        p.kind
                    )));
                }
            }

            let left_slice = &effective_para_xml[scan.content_start..rel_offset];
            let right_slice = &effective_para_xml[rel_offset..scan.close_start];
            match ins_wrapper {
                Some((_, open_tag)) => {
                    let reopened = crate::track::reopen_ins_tag_with_id(&open_tag, tb.alloc_id());
                    (
                        format!("{left_slice}</w:ins>"),
                        format!("{reopened}{right_slice}"),
                    )
                }
                None => (left_slice.to_string(), right_slice.to_string()),
            }
        }
        SplitLocation::MidRun {
            run_rel_span,
            run_open_tag,
            rpr_xml,
            text,
            split_byte_in_text,
            ins_wrapper,
        } => {
            for p in &scan.protected_regions {
                if run_rel_span.start < p.rel_span.end && run_rel_span.end > p.rel_span.start {
                    return Err(ReviewError::Edit(format!(
                        "cannot split inside protected {} element",
                        p.kind
                    )));
                }
            }
            let left_text = &text[..split_byte_in_text];
            let right_text = &text[split_byte_in_text..];
            let rpr = rpr_xml.as_deref().unwrap_or("");
            let right_rpr_owned = rpr_xml
                .as_deref()
                .and_then(crate::track::strip_rpr_change_xml);
            let right_rpr = right_rpr_owned.as_deref().unwrap_or("");
            let left_run = format!("{run_open_tag}{rpr}{}</w:r>", build_wt_xml(left_text));
            let right_run = format!(
                "{run_open_tag}{right_rpr}{}</w:r>",
                build_wt_xml(right_text)
            );

            let prefix = &effective_para_xml[scan.content_start..run_rel_span.start];
            let suffix = &effective_para_xml[run_rel_span.end..scan.close_start];
            match ins_wrapper {
                Some((_, open_tag)) => {
                    let reopened = crate::track::reopen_ins_tag_with_id(&open_tag, tb.alloc_id());
                    (
                        format!("{prefix}{left_run}</w:ins>"),
                        format!("{reopened}{right_run}{suffix}"),
                    )
                }
                None => (
                    format!("{prefix}{left_run}"),
                    format!("{right_run}{suffix}"),
                ),
            }
        }
    };

    let first_para_xml = format!("{}{first_ppr}{first_body}</w:p>", scan.open_tag);
    let second_para_xml = format!("{second_open_tag}{second_ppr}{second_body}</w:p>");
    let replacement = format!("{first_para_xml}{second_para_xml}");

    let mut patches = PatchSet::new();
    patches.replace(para.span, replacement);
    let updated = patches.apply(doc_xml)?;
    verify_well_formed_xml(&updated)?;

    let updated_idx = DocumentIndex::parse(&updated)?;
    let first_start = para.span.start;
    let second_start = para.span.start + first_para_xml.len();

    let first_para = updated_idx
        .paragraphs
        .iter()
        .find(|p| p.span.start == first_start)
        .or_else(|| updated_idx.paragraphs.get(para.index))
        .ok_or_else(|| ReviewError::Edit("failed to locate first split paragraph".to_string()))?;
    let second_para = updated_idx
        .paragraphs
        .iter()
        .find(|p| p.span.start == second_start)
        .or_else(|| updated_idx.paragraphs.get(para.index + 1))
        .ok_or_else(|| ReviewError::Edit("failed to locate second split paragraph".to_string()))?;

    let report = SplitParaReport {
        action: "split_para".to_string(),
        para_idx: first_para.index,
        new_para_idx: second_para.index,
        track_changes: opts.track_changes,
        first_para_text: first_para.final_text.clone(),
        second_para_text: second_para.final_text.clone(),
    };
    Ok((updated, report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate_scan::PartValidationScan;
    use wordx_cite::validate_citations;

    fn wrap_doc(body_inner: &str) -> String {
        format!(
            concat!(
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
                r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" "#,
                r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" "#,
                r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
                r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing">"#,
                r#"<w:body>{}</w:body></w:document>"#
            ),
            body_inner
        )
    }

    #[test]
    fn mid_run_split_preserves_rpr_space_and_strips_para_id() {
        let doc = wrap_doc(
            r#"<w:p w14:paraId="1A2B3C4D" w14:textId="77777777" w:rsidR="00AA11BB"><w:pPr><w:pStyle w:val="BodyText"/></w:pPr><w:r><w:rPr><w:i/><w:sz w:val="22"/></w:rPr><w:t>First half and second half</w:t></w:r></w:p>"#,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();
        let (updated, rep) = edit_split_paragraph(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            &SplitParaOptions {
                anchor: Some("First half ".to_string()),
                before: false,
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(rep.para_idx, 0);
        assert_eq!(rep.new_para_idx, 1);
        assert_eq!(rep.first_para_text, "First half ");
        assert_eq!(rep.second_para_text, "and second half");
        assert!(updated.contains(r#"<w:t xml:space="preserve">First half </w:t>"#));
        assert!(updated.contains(r#"<w:i/><w:sz w:val="22"/>"#));
        let idx2 = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(idx2.paragraphs.len(), 2);
        assert_eq!(idx2.paragraphs[0].para_id.as_deref(), Some("1A2B3C4D"));
        assert_eq!(idx2.paragraphs[1].para_id, None);
        assert_eq!(idx2.paragraphs[1].style.as_deref(), Some("BodyText"));
        assert!(
            !idx2.paragraphs[1]
                .span
                .slice(&updated)
                .contains("w14:textId")
        );
        assert!(
            idx2.paragraphs[1]
                .span
                .slice(&updated)
                .contains(r#"w:rsidR="00AA11BB""#)
        );
    }

    #[test]
    fn anchor_before_occurrence_and_char_offset_split() {
        let doc = wrap_doc(r#"<w:p><w:r><w:t>alpha beta alpha gamma</w:t></w:r></w:p>"#);
        let idx = DocumentIndex::parse(&doc).unwrap();

        let err = edit_split_paragraph(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            &SplitParaOptions {
                anchor: Some("alpha".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("occurrence"));

        let (d1, r1) = edit_split_paragraph(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            &SplitParaOptions {
                anchor: Some("alpha".to_string()),
                occurrence: Some(2),
                before: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r1.first_para_text, "alpha beta ");
        assert_eq!(r1.second_para_text, "alpha gamma");

        let (d2, r2) = edit_split_paragraph(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            &SplitParaOptions {
                char_offset: Some(6),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r2.first_para_text, "alpha ");
        assert_eq!(r2.second_para_text, "beta alpha gamma");
        assert!(DocumentIndex::parse(&d1).is_ok());
        assert!(DocumentIndex::parse(&d2).is_ok());
    }

    #[test]
    fn track_changes_splits_inside_ins_and_strips_heading_props() {
        let doc = wrap_doc(
            r#"<w:p w14:paraId="AAAA0001"><w:pPr><w:pStyle w:val="Heading1"/><w:keepNext/><w:outlineLvl w:val="0"/><w:sectPr><w:pgSz w:w="11906"/></w:sectPr></w:pPr><w:ins w:id="9" w:author="Alice" w:date="2026-10-01T00:00:00Z"><w:r><w:t>Title Part </w:t></w:r><w:r><w:t>Body Part</w:t></w:r></w:ins></w:p>"#,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();
        let (updated, rep) = edit_split_paragraph(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            &SplitParaOptions {
                anchor: Some("Body".to_string()),
                before: true,
                track_changes: true,
                author: "Reviewer".to_string(),
                date_iso: Some("2026-12-05T00:00:00Z".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        assert!(rep.track_changes);
        assert_eq!(rep.first_para_text, "Title Part ");
        assert_eq!(rep.second_para_text, "Body Part");

        let idx2 = DocumentIndex::parse(&updated).unwrap();
        let p0_xml = idx2.paragraphs[0].span.slice(&updated);
        let p1_xml = idx2.paragraphs[1].span.slice(&updated);
        assert!(
            p0_xml.contains(
                r#"<w:ins w:id="10" w:author="Reviewer" w:date="2026-12-05T00:00:00Z"/>"#
            )
        );
        assert!(!p0_xml.contains("<w:sectPr"));
        assert!(p1_xml.contains("<w:sectPr"));
        assert!(!p1_xml.contains("Heading1"));
        assert!(!p1_xml.contains("keepNext"));
        assert!(!p1_xml.contains("outlineLvl"));
        assert!(p0_xml.contains("</w:ins>"));
        assert!(p1_xml.contains(r#"<w:ins w:id="11" w:author="Alice""#));
        assert!(idx2.revision_stats.duplicate_rev_ids.is_empty());
    }

    #[test]
    fn refuses_splits_inside_protected_elements_and_balances_bookmarks() {
        let doc = wrap_doc(concat!(
            r#"<w:p><w:r><w:t>Cite </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1","citationItems":[{"id":1}]} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(Smith, 2020)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:r><w:t xml:space="preserve"> and </w:t></w:r>"#,
            r#"<w:fldSimple w:instr="REF _Ref1"><w:r><w:t>Fig 1</w:t></w:r></w:fldSimple>"#,
            r#"<w:sdt><w:sdtContent><w:r><w:t> SDTVal</w:t></w:r></w:sdtContent></w:sdt>"#,
            r#"<m:oMath><m:r><m:t>x+y</m:t></m:r></m:oMath>"#,
            r#"<w:hyperlink r:id="rId1"><w:r><w:t> LinkText</w:t></w:r></w:hyperlink>"#,
            r#"<w:r><w:drawing><wp:inline><wp:docPr id="1" name="Pic"/><w:txbxContent><w:p><w:r><w:t>FigureBox</w:t></w:r></w:p></w:txbxContent></wp:inline></w:drawing></w:r>"#,
            r#"<w:del w:id="3" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:delText> DeletedSpan</w:delText></w:r></w:del>"#,
            r#"<w:bookmarkStart w:id="5" w:name="BmSpan"/><w:r><w:t xml:space="preserve"> tail one tail two</w:t></w:r><w:bookmarkEnd w:id="5"/>"#,
            r#"</w:p>"#
        ));
        let idx = DocumentIndex::parse(&doc).unwrap();

        for bad in [
            "Smith",
            "Fig 1",
            "SDTVal",
            "x+y",
            "LinkText",
            "FigureBox",
            "DeletedSpan",
        ] {
            let err = edit_split_paragraph(
                &doc,
                &idx,
                &ParaSelector::Index(0),
                &SplitParaOptions {
                    anchor: Some(bad.to_string()),
                    ..Default::default()
                },
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("protected"),
                "expected protected refusal for '{bad}', got: {err}"
            );
        }

        let cite_off_err = edit_split_paragraph(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            &SplitParaOptions {
                char_offset: Some(8),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(cite_off_err.to_string().contains("protected field"));

        let (updated, rep) = edit_split_paragraph(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            &SplitParaOptions {
                anchor: Some("tail two".to_string()),
                before: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(rep.first_para_text.ends_with("tail one "));
        assert_eq!(rep.second_para_text, "tail two");

        let idx2 = DocumentIndex::parse(&updated).unwrap();
        assert!(validate_citations(&updated, &idx2).is_ok());
        assert!(
            PartValidationScan::scan("word/document.xml", &updated)
                .bookmark_issues
                .is_empty()
        );
    }

    #[test]
    fn split_inside_ins_mid_run_and_boundary_allocate_unique_rev_ids() {
        let doc = wrap_doc(
            r#"<w:p><w:ins w:id="9" w:author="Alice" w:date="2026-10-01T00:00:00Z"><w:r><w:t>HelloWorld</w:t></w:r></w:ins></w:p>"#,
        );
        let idx = DocumentIndex::parse(&doc).unwrap();
        let (mid_updated, mid_rep) = edit_split_paragraph(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            &SplitParaOptions {
                anchor: Some("World".to_string()),
                before: true,
                track_changes: false,
                ..Default::default()
            },
        )
        .unwrap();
        let mid_idx = crate::track::assert_clean_ins_xml(&mid_updated, "split_mid_run");
        assert_eq!(mid_rep.first_para_text, "Hello");
        assert_eq!(mid_rep.second_para_text, "World");
        assert_eq!(mid_idx.revision_stats.ins_count, 2);

        let doc_boundary = wrap_doc(
            r#"<w:p><w:ins w:id="9" w:author="Alice" w:date="2026-10-01T00:00:00Z"><w:r><w:t>First </w:t></w:r><w:r><w:t>Second</w:t></w:r></w:ins></w:p>"#,
        );
        let idx_b = DocumentIndex::parse(&doc_boundary).unwrap();
        let (bnd_updated, _) = edit_split_paragraph(
            &doc_boundary,
            &idx_b,
            &ParaSelector::Index(0),
            &SplitParaOptions {
                anchor: Some("Second".to_string()),
                before: true,
                track_changes: false,
                ..Default::default()
            },
        )
        .unwrap();
        let bnd_idx = crate::track::assert_clean_ins_xml(&bnd_updated, "split_boundary");
        assert_eq!(bnd_idx.revision_stats.ins_count, 2);
    }

    #[test]
    fn split_tracked_with_ppr_change_and_sect_pr_places_ins_in_top_level_rpr() {
        let doc = wrap_doc(concat!(
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/>"#,
            r#"<w:sectPr><w:pgSz w:w="11906"/></w:sectPr>"#,
            r#"<w:pPrChange w:id="9" w:author="Old" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:pPr><w:rPr><w:b/></w:rPr></w:pPr>"#,
            r#"</w:pPrChange></w:pPr>"#,
            r#"<w:r><w:t>First sentence. Second sentence.</w:t></w:r></w:p>"#,
        ));
        let idx = DocumentIndex::parse(&doc).unwrap();
        let (updated, _) = edit_split_paragraph(
            &doc,
            &idx,
            &ParaSelector::Index(0),
            &SplitParaOptions {
                anchor: Some("First sentence.".to_string()),
                track_changes: true,
                author: "Editor".to_string(),
                date_iso: Some("2026-02-01T00:00:00Z".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        let p0_end = updated.find("</w:p>").unwrap();
        let p0 = &updated[..p0_end];
        let p1 = &updated[p0_end..];
        let rpr_ins_pos = p0.find("<w:rPr><w:ins ").unwrap();
        let change_pos = p0.find("<w:pPrChange").unwrap();
        assert!(rpr_ins_pos < change_pos, "{p0}");
        assert!(!p0.contains("<w:sectPr"), "{p0}");
        assert!(p0.contains(r#"<w:pPr><w:rPr><w:b/></w:rPr></w:pPr></w:pPrChange>"#));
        assert!(p1.contains("<w:sectPr>"));

        let direct = inject_first_para_ins_marker(
            concat!(
                r#"<w:pPr><w:pStyle w:val="Normal"/>"#,
                r#"<w:sectPr><w:pgSz w:w="11906"/></w:sectPr>"#,
                r#"<w:pPrChange w:id="9" w:author="Old" w:date="2026-01-01T00:00:00Z">"#,
                r#"<w:pPr><w:rPr><w:b/></w:rPr></w:pPr>"#,
                r#"</w:pPrChange></w:pPr>"#,
            ),
            42,
            "Editor",
            "2026-02-01T00:00:00Z",
        );
        let d_rpr = direct.find("<w:rPr><w:ins ").unwrap();
        let d_sect = direct.find("<w:sectPr>").unwrap();
        let d_chg = direct.find("<w:pPrChange").unwrap();
        assert!(d_rpr < d_sect && d_sect < d_chg, "{direct}");
    }

    #[test]
    fn anchored_split_succeeds_after_earlier_body_field_and_rejects_cross_paragraph_field_anchor() {
        // Case 1: Balanced complex field in p0, followed by editable target paragraph p1.
        let doc_after_field = wrap_doc(concat!(
            r#"<w:p><w:r><w:t xml:space="preserve">Ref </w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> PAGE </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>1</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>First half. Second half.</w:t></w:r></w:p>"#,
        ));
        let idx1 = DocumentIndex::parse(&doc_after_field).unwrap();
        let (updated, rep) = edit_split_paragraph(
            &doc_after_field,
            &idx1,
            &ParaSelector::Index(1),
            &SplitParaOptions {
                anchor: Some("First half.".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep.first_para_text, "First half.");
        assert_eq!(rep.second_para_text, " Second half.");
        verify_well_formed_xml(&updated).unwrap();

        // Case 2: Cross-paragraph complex field opens in p0 and ends in p1.
        // Anchored split on text inside the field result in p1 must be rejected,
        // while anchored split on editable text after <w:fldChar w:fldCharType="end"/> succeeds.
        let doc_cross_para_field = wrap_doc(concat!(
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> REF Sec1 </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Field part A</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>FIELD_RESULT_ANCHOR</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:r><w:t> Editable lead. Editable tail.</w:t></w:r></w:p>"#,
        ));
        let idx2 = DocumentIndex::parse(&doc_cross_para_field).unwrap();
        assert_eq!(
            idx2.incoming_complex_fields(idx2.paragraphs[1].span.start),
            &[true]
        );

        let err = edit_split_paragraph(
            &doc_cross_para_field,
            &idx2,
            &ParaSelector::Index(1),
            &SplitParaOptions {
                anchor: Some("FIELD_RESULT_ANCHOR".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("protected") || err.to_string().contains("not found"),
            "unexpected error: {err}"
        );

        let (split_ok, rep_ok) = edit_split_paragraph(
            &doc_cross_para_field,
            &idx2,
            &ParaSelector::Index(1),
            &SplitParaOptions {
                anchor: Some("Editable lead.".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(rep_ok.first_para_text.ends_with("Editable lead."));
        assert_eq!(rep_ok.second_para_text, " Editable tail.");
        verify_well_formed_xml(&split_ok).unwrap();
    }
}
