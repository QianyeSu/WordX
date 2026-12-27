use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, PatchSet, RunBuilder, escape_xml_text, extract_para_style_template,
    space_preserve_attr,
};

use crate::ReviewError;

/// Classified type of a Word Content Control (`<w:sdt>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SdtKind {
    Text,
    RichText,
    Date,
    Dropdown,
    Checkbox,
    Citation,
    Other,
}

/// Summary metadata for a `<w:sdt>` content control returned by `sdt_list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdtInfo {
    pub idx: usize,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub alias: Option<String>,
    pub kind: SdtKind,
    #[serde(default)]
    pub lock: Option<String>,
    pub locked: bool,
    pub has_data_binding: bool,
    pub text_preview: String,
}

/// Full inspected details of a single `<w:sdt>` content control returned by `sdt_get`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdtDetail {
    pub idx: usize,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub alias: Option<String>,
    pub kind: SdtKind,
    #[serde(default)]
    pub lock: Option<String>,
    pub locked: bool,
    pub has_data_binding: bool,
    pub text: String,
    #[serde(default)]
    pub para_idx: Option<usize>,
}

/// Targets a specific `<w:sdt>` by 0-based index, `w:id`, `w:tag`, or `w:alias`.
#[derive(Debug, Clone)]
pub enum SdtSelector {
    Index(usize),
    Id(String),
    Tag(String),
    Alias(String),
}

impl SdtSelector {
    pub fn from_args(
        idx: Option<usize>,
        id: Option<&str>,
        tag: Option<&str>,
        alias: Option<&str>,
    ) -> Result<Self, ReviewError> {
        let mut chosen: Option<Self> = None;
        let mut count = 0usize;

        if let Some(i) = idx {
            chosen = Some(Self::Index(i));
            count += 1;
        }
        if let Some(v) = id.map(str::trim).filter(|s| !s.is_empty()) {
            chosen = Some(Self::Id(v.to_string()));
            count += 1;
        }
        if let Some(v) = tag.map(str::trim).filter(|s| !s.is_empty()) {
            chosen = Some(Self::Tag(v.to_string()));
            count += 1;
        }
        if let Some(v) = alias.map(str::trim).filter(|s| !s.is_empty()) {
            chosen = Some(Self::Alias(v.to_string()));
            count += 1;
        }

        match (count, chosen) {
            (1, Some(sel)) => Ok(sel),
            (0, _) => Err(ReviewError::Edit(
                "must specify one SDT selector: --idx, --id, --tag, or --alias".into(),
            )),
            _ => Err(ReviewError::Edit(
                "specify only one SDT selector (--idx, --id, --tag, or --alias)".into(),
            )),
        }
    }
}

/// Summary returned after updating a `<w:sdt>` content control via `sdt_set`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdtSetReport {
    pub idx: usize,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub alias: Option<String>,
    pub kind: SdtKind,
    pub previous_text: String,
    pub new_text: String,
    pub forced: bool,
}

#[derive(Debug, Clone)]
struct ParsedSdt {
    idx: usize,
    id: Option<String>,
    tag: Option<String>,
    alias: Option<String>,
    kind: SdtKind,
    lock: Option<String>,
    locked: bool,
    has_data_binding: bool,
    text: String,
    para_idx: Option<usize>,
    inside_para: bool,
    showing_plc_hdr_span: Option<ByteSpan>,
    checkbox_span: Option<ByteSpan>,
    checked_span: Option<ByteSpan>,
    content_open_end: Option<usize>,
    content_close_start: Option<usize>,
    content_self_closing_span: Option<ByteSpan>,
}

/// Lists all `<w:sdt>` content controls in document order (skipping `<mc:Fallback>`).
pub fn sdt_list(xml: &str) -> Result<Vec<SdtInfo>, ReviewError> {
    let items = parse_sdts(xml)?;
    Ok(items
        .into_iter()
        .map(|s| SdtInfo {
            idx: s.idx,
            id: s.id,
            tag: s.tag,
            alias: s.alias,
            kind: s.kind,
            lock: s.lock,
            locked: s.locked,
            has_data_binding: s.has_data_binding,
            text_preview: make_preview(&s.text, 120),
        })
        .collect())
}

/// Inspects a single `<w:sdt>` content control selected by index, `id`, `tag`, or `alias`.
pub fn sdt_get(xml: &str, selector: &SdtSelector) -> Result<SdtDetail, ReviewError> {
    let items = parse_sdts(xml)?;
    let target = resolve_sdt(&items, selector)?;
    Ok(SdtDetail {
        idx: target.idx,
        id: target.id.clone(),
        tag: target.tag.clone(),
        alias: target.alias.clone(),
        kind: target.kind,
        lock: target.lock.clone(),
        locked: target.locked,
        has_data_binding: target.has_data_binding,
        text: target.text.clone(),
        para_idx: target.para_idx,
    })
}

/// Updates `<w:sdtContent>` text runs inside the selected `<w:sdt>` via `PatchSet`,
/// preserving `<w:sdtPr>` (including `<w:dataBinding>`, `<w:tag>`, `<w:id>`) and existing
/// `<w:rPr>` run formatting. Refuses locked or citation controls unless `force` is `true`.
pub fn sdt_set(
    xml: &str,
    selector: &SdtSelector,
    new_text: &str,
    force: bool,
) -> Result<(String, SdtSetReport), ReviewError> {
    let items = parse_sdts(xml)?;
    let target = resolve_sdt(&items, selector)?;

    if target.kind == SdtKind::Citation && !force {
        return Err(ReviewError::Edit(format!(
            "refusing to overwrite citation content control #{} (tag={:?}); use wordx cite commands or pass --force",
            target.idx, target.tag
        )));
    }
    if target.locked && !force {
        return Err(ReviewError::Edit(format!(
            "content control #{} is locked ({}); pass --force to override",
            target.idx,
            target.lock.as_deref().unwrap_or("locked")
        )));
    }

    let (checkbox_toggle, effective_text) = if target.kind == SdtKind::Checkbox {
        let lower = new_text.trim().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "1" | "true" | "yes" | "on" | "checked" | "☒" | "☑"
        ) {
            let glyph = if matches!(new_text.trim(), "☒" | "☑") {
                new_text
            } else {
                "\u{2612}"
            };
            (Some(true), glyph)
        } else if matches!(
            lower.as_str(),
            "0" | "false" | "no" | "off" | "unchecked" | "☐" | "□"
        ) {
            let glyph = if matches!(new_text.trim(), "☐" | "□") {
                new_text
            } else {
                "\u{2610}"
            };
            (Some(false), glyph)
        } else {
            (None, new_text)
        }
    } else {
        (None, new_text)
    };

    let mut patches = PatchSet::new();
    if !effective_text.is_empty()
        && let Some(plc_span) = target.showing_plc_hdr_span
    {
        patches.delete(plc_span);
    }

    if let Some(checked) = checkbox_toggle {
        let new_val = if checked { "1" } else { "0" };
        if let Some(cs) = target.checked_span {
            patches.replace(cs, format!(r#"<w14:checked w14:val="{new_val}"/>"#));
        } else if let Some(cb_span) = target.checkbox_span {
            let raw_cb = cb_span.slice(xml);
            if let Some(prefix) = raw_cb.trim_end().strip_suffix("/>") {
                patches.replace(
                    cb_span,
                    format!(r#"{prefix}><w14:checked w14:val="{new_val}"/></w14:checkbox>"#),
                );
            } else if let Some(open_end_rel) = raw_cb.find('>') {
                patches.insert_at(
                    cb_span.start + open_end_rel + 1,
                    format!(r#"<w14:checked w14:val="{new_val}"/>"#),
                );
            }
        }
    }

    if let Some(self_close_span) = target.content_self_closing_span {
        let inner = if target.inside_para {
            build_inline_runs_xml(effective_text, "")
        } else {
            build_block_paras_xml(effective_text, "", &Default::default())
        };
        let open_slice = self_close_span.slice(xml);
        let open_prefix = open_slice
            .strip_suffix("/>")
            .map(str::trim_end)
            .unwrap_or("<w:sdtContent");
        patches.replace(
            self_close_span,
            format!("{open_prefix}>{inner}</w:sdtContent>"),
        );
    } else if let (Some(c_open_end), Some(c_close_start)) =
        (target.content_open_end, target.content_close_start)
    {
        let content_inner = &xml[c_open_end..c_close_start];
        let para_spans = collect_direct_para_spans(content_inner, c_open_end);

        if let Some(first_p) = para_spans.first() {
            let tpl = extract_para_style_template(first_p.slice(xml));
            let rebuilt = build_block_paras_xml(effective_text, &tpl.p_pr_xml, &tpl.run_style);
            patches.replace(*first_p, rebuilt);
            for extra_p in &para_spans[1..] {
                patches.delete(*extra_p);
            }
        } else if !target.inside_para {
            if !collect_direct_child_spans(content_inner, c_open_end, "w:tr").is_empty()
                || !collect_direct_child_spans(content_inner, c_open_end, "w:tc").is_empty()
            {
                return Err(ReviewError::Edit(format!(
                    "refusing to overwrite structural row/cell content control #{} with plain paragraphs",
                    target.idx
                )));
            }
            let rebuilt = build_block_paras_xml(effective_text, "", &Default::default());
            if content_inner.contains("<w:tbl") || content_inner.contains("<w:sdt") {
                patches.insert_at(c_open_end, rebuilt);
            } else {
                patches.replace(
                    ByteSpan {
                        start: c_open_end,
                        end: c_close_start,
                    },
                    rebuilt,
                );
            }
        } else {
            let first_rpr = extract_first_rpr_xml(content_inner).unwrap_or_default();
            let rebuilt = build_inline_runs_xml(effective_text, &first_rpr);
            if content_inner.contains("<w:sdt") {
                let direct_run_spans = collect_direct_run_spans(content_inner, c_open_end);
                if let Some(first_r) = direct_run_spans.first() {
                    patches.replace(*first_r, rebuilt);
                    for extra_r in &direct_run_spans[1..] {
                        patches.delete(*extra_r);
                    }
                } else {
                    patches.insert_at(c_open_end, rebuilt);
                }
            } else {
                patches.replace(
                    ByteSpan {
                        start: c_open_end,
                        end: c_close_start,
                    },
                    rebuilt,
                );
            }
        }
    } else {
        return Err(ReviewError::Edit(format!(
            "content control #{} has no <w:sdtContent> element",
            target.idx
        )));
    }

    let updated = patches.apply(xml)?;
    Ok((
        updated,
        SdtSetReport {
            idx: target.idx,
            id: target.id.clone(),
            tag: target.tag.clone(),
            alias: target.alias.clone(),
            kind: target.kind,
            previous_text: target.text.clone(),
            new_text: effective_text.to_string(),
            forced: force,
        },
    ))
}

fn resolve_sdt<'a>(
    items: &'a [ParsedSdt],
    selector: &SdtSelector,
) -> Result<&'a ParsedSdt, ReviewError> {
    match selector {
        SdtSelector::Index(i) => items.get(*i).ok_or_else(|| {
            ReviewError::Edit(format!("SDT index {i} out of range (0..{})", items.len()))
        }),
        SdtSelector::Id(id) => items
            .iter()
            .find(|s| s.id.as_deref() == Some(id.as_str()))
            .ok_or_else(|| ReviewError::Edit(format!("no content control found with id '{id}'"))),
        SdtSelector::Tag(tag) => items
            .iter()
            .find(|s| s.tag.as_deref() == Some(tag.as_str()))
            .ok_or_else(|| ReviewError::Edit(format!("no content control found with tag '{tag}'"))),
        SdtSelector::Alias(alias) => items
            .iter()
            .find(|s| s.alias.as_deref() == Some(alias.as_str()))
            .ok_or_else(|| {
                ReviewError::Edit(format!("no content control found with alias '{alias}'"))
            }),
    }
}

fn parse_sdts(xml: &str) -> Result<Vec<ParsedSdt>, ReviewError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    struct ActiveSdt {
        idx: usize,
        id: Option<String>,
        tag: Option<String>,
        alias: Option<String>,
        explicit_kind: Option<SdtKind>,
        lock: Option<String>,
        has_data_binding: bool,
        text: String,
        para_idx: Option<usize>,
        inside_para: bool,
        pr_depth: usize,
        content_depth: usize,
        showing_plc_hdr_start: Option<usize>,
        showing_plc_hdr_span: Option<ByteSpan>,
        checkbox_start: Option<usize>,
        checkbox_span: Option<ByteSpan>,
        checked_start: Option<usize>,
        checked_span: Option<ByteSpan>,
        content_open_end: Option<usize>,
        content_close_start: Option<usize>,
        content_self_closing_span: Option<ByteSpan>,
    }

    let mut stack: Vec<ActiveSdt> = Vec::new();
    let mut done: Vec<ParsedSdt> = Vec::new();
    let mut next_sdt_idx = 0usize;
    let mut next_para_idx = 0usize;
    let mut para_stack: Vec<usize> = Vec::new();
    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut in_t = false;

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
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }

                match qn.as_ref() {
                    "w:p" => {
                        let p_idx = next_para_idx;
                        next_para_idx += 1;
                        para_stack.push(p_idx);
                        for active in &mut stack {
                            if active.content_depth > 0
                                && !active.text.is_empty()
                                && !active.text.ends_with('\n')
                            {
                                active.text.push('\n');
                            }
                        }
                    }
                    "w:del" | "w:moveFrom" => del_depth += 1,
                    "w:t" => in_t = true,
                    "w:sdt" => {
                        let idx = next_sdt_idx;
                        next_sdt_idx += 1;
                        stack.push(ActiveSdt {
                            idx,
                            id: None,
                            tag: None,
                            alias: None,
                            explicit_kind: None,
                            lock: None,
                            has_data_binding: false,
                            text: String::new(),
                            para_idx: para_stack.last().copied(),
                            inside_para: !para_stack.is_empty(),
                            pr_depth: 0,
                            content_depth: 0,
                            showing_plc_hdr_start: None,
                            showing_plc_hdr_span: None,
                            checkbox_start: None,
                            checkbox_span: None,
                            checked_start: None,
                            checked_span: None,
                            content_open_end: None,
                            content_close_start: None,
                            content_self_closing_span: None,
                        });
                    }
                    "w:sdtPr" => {
                        if let Some(top) = stack.last_mut() {
                            if top.content_depth == 0 {
                                top.pr_depth += 1;
                            }
                        }
                    }
                    "w:sdtContent" => {
                        if let Some(top) = stack.last_mut() {
                            if top.content_depth == 0 && top.content_open_end.is_none() {
                                top.content_open_end = Some(ev_end);
                            }
                            top.content_depth += 1;
                        }
                    }
                    _ => {
                        if let Some(top) = stack.last_mut() {
                            if top.pr_depth > 0 && top.content_depth == 0 {
                                match qn.as_ref() {
                                    "w:showingPlcHdr" if top.showing_plc_hdr_span.is_none() => {
                                        top.showing_plc_hdr_start = Some(ev_start);
                                    }
                                    "w14:checkbox" if top.checkbox_span.is_none() => {
                                        top.checkbox_start = Some(ev_start);
                                    }
                                    "w14:checked" if top.checked_span.is_none() => {
                                        top.checked_start = Some(ev_start);
                                    }
                                    _ => {}
                                }
                                apply_sdt_pr_element(
                                    e,
                                    &mut top.id,
                                    &mut top.tag,
                                    &mut top.alias,
                                    &mut top.lock,
                                    &mut top.has_data_binding,
                                    &mut top.explicit_kind,
                                );
                            }
                        }
                    }
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 {
                    continue;
                }
                let qn = e.name();
                match qn.as_ref() {
                    "w:p" => next_para_idx += 1,
                    "w:sdt" => {
                        let idx = next_sdt_idx;
                        next_sdt_idx += 1;
                        done.push(ParsedSdt {
                            idx,
                            id: None,
                            tag: None,
                            alias: None,
                            kind: SdtKind::Other,
                            lock: None,
                            locked: false,
                            has_data_binding: false,
                            text: String::new(),
                            para_idx: para_stack.last().copied(),
                            inside_para: !para_stack.is_empty(),
                            showing_plc_hdr_span: None,
                            checkbox_span: None,
                            checked_span: None,
                            content_open_end: None,
                            content_close_start: None,
                            content_self_closing_span: None,
                        });
                    }
                    "w:sdtContent" => {
                        if let Some(top) = stack.last_mut() {
                            if top.content_depth == 0 && top.content_self_closing_span.is_none() {
                                top.content_self_closing_span = Some(ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                });
                            }
                        }
                    }
                    "w:br" | "w:cr" if del_depth == 0 => {
                        for active in &mut stack {
                            if active.content_depth > 0 {
                                active.text.push('\n');
                            }
                        }
                    }
                    _ => {
                        if let Some(top) = stack.last_mut() {
                            if top.pr_depth > 0 && top.content_depth == 0 {
                                match qn.as_ref() {
                                    "w:showingPlcHdr" if top.showing_plc_hdr_span.is_none() => {
                                        top.showing_plc_hdr_span = Some(ByteSpan {
                                            start: ev_start,
                                            end: ev_end,
                                        });
                                    }
                                    "w14:checkbox" if top.checkbox_span.is_none() => {
                                        top.checkbox_span = Some(ByteSpan {
                                            start: ev_start,
                                            end: ev_end,
                                        });
                                    }
                                    "w14:checked" if top.checked_span.is_none() => {
                                        top.checked_span = Some(ByteSpan {
                                            start: ev_start,
                                            end: ev_end,
                                        });
                                    }
                                    _ => {}
                                }
                                apply_sdt_pr_element(
                                    e,
                                    &mut top.id,
                                    &mut top.tag,
                                    &mut top.alias,
                                    &mut top.lock,
                                    &mut top.has_data_binding,
                                    &mut top.explicit_kind,
                                );
                            }
                        }
                    }
                }
            }
            Event::Text(ref e) if in_t && del_depth == 0 && fallback_depth == 0 => {
                let t = e.xml10_content();
                for active in &mut stack {
                    if active.content_depth > 0 {
                        active.text.push_str(&t);
                    }
                }
            }
            Event::GeneralRef(ref e) if in_t && del_depth == 0 && fallback_depth == 0 => {
                if let Ok(t) = wordx_span::decode_general_ref(e) {
                    for active in &mut stack {
                        if active.content_depth > 0 {
                            active.text.push_str(&t);
                        }
                    }
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }

                match qn.as_ref() {
                    "w:p" => {
                        para_stack.pop();
                    }
                    "w:del" | "w:moveFrom" => del_depth = del_depth.saturating_sub(1),
                    "w:t" => in_t = false,
                    "w:showingPlcHdr" => {
                        if let Some(top) = stack.last_mut()
                            && top.pr_depth > 0
                            && top.content_depth == 0
                            && let Some(s) = top.showing_plc_hdr_start.take()
                        {
                            top.showing_plc_hdr_span = Some(ByteSpan {
                                start: s,
                                end: ev_end,
                            });
                        }
                    }
                    "w14:checkbox" => {
                        if let Some(top) = stack.last_mut()
                            && top.pr_depth > 0
                            && top.content_depth == 0
                            && let Some(s) = top.checkbox_start.take()
                        {
                            top.checkbox_span = Some(ByteSpan {
                                start: s,
                                end: ev_end,
                            });
                        }
                    }
                    "w14:checked" => {
                        if let Some(top) = stack.last_mut()
                            && top.pr_depth > 0
                            && top.content_depth == 0
                            && let Some(s) = top.checked_start.take()
                        {
                            top.checked_span = Some(ByteSpan {
                                start: s,
                                end: ev_end,
                            });
                        }
                    }
                    "w:sdtPr" => {
                        if let Some(top) = stack.last_mut() {
                            if top.content_depth == 0 {
                                top.pr_depth = top.pr_depth.saturating_sub(1);
                            }
                        }
                    }
                    "w:sdtContent" => {
                        if let Some(top) = stack.last_mut() {
                            top.content_depth = top.content_depth.saturating_sub(1);
                            if top.content_depth == 0 && top.content_close_start.is_none() {
                                top.content_close_start = Some(ev_start);
                            }
                        }
                    }
                    "w:sdt" => {
                        if let Some(finished) = stack.pop() {
                            let is_citation = finished.explicit_kind == Some(SdtKind::Citation)
                                || finished.tag.as_deref().is_some_and(|t| {
                                    let up = t.to_ascii_uppercase();
                                    up.contains("MENDELEY")
                                        || up.contains("ZOTERO")
                                        || up.contains("CITATION")
                                });
                            let kind = if is_citation {
                                SdtKind::Citation
                            } else {
                                finished.explicit_kind.unwrap_or(SdtKind::Other)
                            };
                            let locked = finished
                                .lock
                                .as_deref()
                                .is_some_and(|l| !l.eq_ignore_ascii_case("unlocked"));
                            done.push(ParsedSdt {
                                idx: finished.idx,
                                id: finished.id,
                                tag: finished.tag,
                                alias: finished.alias,
                                kind,
                                lock: finished.lock,
                                locked,
                                has_data_binding: finished.has_data_binding,
                                text: finished.text,
                                para_idx: finished.para_idx,
                                inside_para: finished.inside_para,
                                showing_plc_hdr_span: finished.showing_plc_hdr_span,
                                checkbox_span: finished.checkbox_span,
                                checked_span: finished.checked_span,
                                content_open_end: finished.content_open_end,
                                content_close_start: finished.content_close_start,
                                content_self_closing_span: finished.content_self_closing_span,
                            });
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    done.sort_by_key(|s| s.idx);
    Ok(done)
}

fn apply_sdt_pr_element(
    e: &quick_xml::events::BytesStart<'_>,
    id: &mut Option<String>,
    tag: &mut Option<String>,
    alias: &mut Option<String>,
    lock: &mut Option<String>,
    has_data_binding: &mut bool,
    explicit_kind: &mut Option<SdtKind>,
) {
    let lname = e.local_name();
    match lname.as_ref() {
        "id" => *id = attr_val(e, "w:val"),
        "tag" => *tag = attr_val(e, "w:val"),
        "alias" => *alias = attr_val(e, "w:val"),
        "lock" => *lock = attr_val(e, "w:val"),
        "dataBinding" => *has_data_binding = true,
        "checkbox" => *explicit_kind = Some(SdtKind::Checkbox),
        "citation" | "bibliography" => *explicit_kind = Some(SdtKind::Citation),
        "date" => *explicit_kind = Some(SdtKind::Date),
        "dropDownList" | "comboBox" => *explicit_kind = Some(SdtKind::Dropdown),
        "text" => {
            if explicit_kind.is_none() {
                *explicit_kind = Some(SdtKind::Text);
            }
        }
        "richText" => {
            if explicit_kind.is_none() {
                *explicit_kind = Some(SdtKind::RichText);
            }
        }
        _ => {}
    }
}

fn attr_val(e: &quick_xml::events::BytesStart<'_>, key: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == key {
            return Some(
                attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| attr.value.to_string()),
            );
        }
    }
    None
}

fn make_preview(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        text.to_string()
    } else {
        let mut s: String = text.chars().take(max_chars).collect();
        s.push_str("...");
        s
    }
}

fn collect_direct_child_spans(
    content_inner: &str,
    base_offset: usize,
    target_tag: &str,
) -> Vec<ByteSpan> {
    let mut reader = Reader::from_str(content_inner);
    reader.config_mut().trim_text(false);
    let mut spans = Vec::new();
    let mut depth = 0usize;
    let mut target_start = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(e) => e,
            Err(_) => break,
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                depth += 1;
                if depth == 1 && e.name().as_ref() == target_tag {
                    target_start = ev_start;
                }
            }
            Event::Empty(ref e) => {
                if depth == 0 && e.name().as_ref() == target_tag {
                    spans.push(ByteSpan {
                        start: base_offset + ev_start,
                        end: base_offset + ev_end,
                    });
                }
            }
            Event::End(ref e) => {
                if depth == 1 && e.name().as_ref() == target_tag {
                    spans.push(ByteSpan {
                        start: base_offset + target_start,
                        end: base_offset + ev_end,
                    });
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    spans
}

fn collect_direct_para_spans(content_inner: &str, base_offset: usize) -> Vec<ByteSpan> {
    collect_direct_child_spans(content_inner, base_offset, "w:p")
}

fn collect_direct_run_spans(content_inner: &str, base_offset: usize) -> Vec<ByteSpan> {
    collect_direct_child_spans(content_inner, base_offset, "w:r")
}

fn extract_first_rpr_xml(content_inner: &str) -> Option<String> {
    let mut reader = Reader::from_str(content_inner);
    reader.config_mut().trim_text(false);
    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut sdt_depth = 0usize;
    let mut in_run = false;
    let mut rpr_depth = 0usize;
    let mut rpr_change_depth = 0usize;
    let mut rpr_start: Option<usize> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(e) => e,
            Err(_) => break,
        };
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
                if qname == "w:del" || qname == "w:moveFrom" {
                    del_depth += 1;
                    continue;
                }
                if del_depth > 0 {
                    continue;
                }
                if qname == "w:sdt" {
                    sdt_depth += 1;
                    continue;
                }
                if sdt_depth > 0 {
                    continue;
                }
                match qname {
                    "w:r" => in_run = true,
                    "w:rPrChange" if rpr_depth > 0 => rpr_change_depth += 1,
                    "w:rPr" if in_run && rpr_change_depth == 0 => {
                        if rpr_depth == 0 {
                            rpr_start = Some(ev_start);
                        }
                        rpr_depth += 1;
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || del_depth > 0 || sdt_depth > 0 {
                    continue;
                }
                if in_run && rpr_change_depth == 0 && rpr_depth == 0 && e.name().as_ref() == "w:rPr"
                {
                    return Some(content_inner[ev_start..ev_end].to_string());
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
                if qname == "w:del" || qname == "w:moveFrom" {
                    del_depth = del_depth.saturating_sub(1);
                    continue;
                }
                if del_depth > 0 {
                    continue;
                }
                if qname == "w:sdt" {
                    sdt_depth = sdt_depth.saturating_sub(1);
                    continue;
                }
                if sdt_depth > 0 {
                    continue;
                }
                match qname {
                    "w:rPrChange" if rpr_change_depth > 0 => {
                        rpr_change_depth -= 1;
                    }
                    "w:rPr" if rpr_change_depth == 0 && rpr_depth > 0 => {
                        rpr_depth -= 1;
                        if rpr_depth == 0
                            && let Some(start) = rpr_start.take()
                        {
                            return Some(content_inner[start..ev_end].to_string());
                        }
                    }
                    "w:r" if rpr_depth == 0 => in_run = false,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    None
}

fn build_inline_runs_xml(text: &str, rpr_xml: &str) -> String {
    let lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    if lines.len() <= 1 {
        let line = lines.first().copied().unwrap_or("");
        return format!(
            "<w:r>{rpr_xml}<w:t{}>{}</w:t></w:r>",
            space_preserve_attr(line),
            escape_xml_text(line)
        );
    }
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.push_str(&format!("<w:r>{rpr_xml}<w:br/></w:r>"));
        }
        out.push_str(&format!(
            "<w:r>{rpr_xml}<w:t{}>{}</w:t></w:r>",
            space_preserve_attr(line),
            escape_xml_text(line)
        ));
    }
    out
}

fn build_block_paras_xml(text: &str, p_pr_xml: &str, run_style: &wordx_span::RunStyle) -> String {
    let mut out = String::new();
    for raw_line in text.split('\n') {
        let line = raw_line.trim_end_matches('\r');
        let run_xml = if line.is_empty() {
            String::new()
        } else {
            RunBuilder::from_style(line, run_style).build_xml()
        };
        out.push_str(&format!("<w:p>{p_pr_xml}{run_xml}</w:p>"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_gets_and_updates_inline_and_block_sdts_preserving_sdt_pr_and_rpr() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Title: </w:t></w:r>"#,
            r#"<w:sdt><w:sdtPr><w:alias w:val="PaperTitle"/><w:tag w:val="title_tag"/><w:id w:val="101"/><w:dataBinding w:xpath="/root/title"/><w:text/></w:sdtPr>"#,
            r#"<w:sdtContent><w:r><w:rPr><w:b/><w:color w:val="1F4E79"/></w:rPr><w:t>Draft Title</w:t></w:r></w:sdtContent></w:sdt>"#,
            r#"</w:p>"#,
            r#"<w:sdt><w:sdtPr><w:alias w:val="LockedNotes"/><w:tag w:val="locked_tag"/><w:id w:val="102"/><w:lock w:val="sdtContentLocked"/><w:richText/></w:sdtPr>"#,
            r#"<w:sdtContent><w:p><w:pPr><w:pStyle w:val="BodyText"/></w:pPr><w:r><w:t>Locked body</w:t></w:r></w:p></w:sdtContent></w:sdt>"#,
            r#"<w:p><w:sdt><w:sdtPr><w:tag w:val="MENDELEY_CITATION_v3"/><w:id w:val="103"/></w:sdtPr><w:sdtContent><w:r><w:t>(Smith, 2024)</w:t></w:r></w:sdtContent></w:sdt></w:p>"#,
            r#"</w:body></w:document>"#
        );

        let list = sdt_list(doc).unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].kind, SdtKind::Text);
        assert!(list[0].has_data_binding);
        assert!(!list[0].locked);
        assert_eq!(list[0].text_preview, "Draft Title");

        assert_eq!(list[1].kind, SdtKind::RichText);
        assert!(list[1].locked);
        assert_eq!(list[1].lock.as_deref(), Some("sdtContentLocked"));

        assert_eq!(list[2].kind, SdtKind::Citation);

        let detail = sdt_get(doc, &SdtSelector::Tag("title_tag".into())).unwrap();
        assert_eq!(detail.text, "Draft Title");
        assert_eq!(detail.para_idx, Some(0));

        // Update inline SDT preserving <w:sdtPr> (including dataBinding) and <w:rPr>
        let (u1, rep1) = sdt_set(
            doc,
            &SdtSelector::Alias("PaperTitle".into()),
            "Final Title",
            false,
        )
        .unwrap();
        assert_eq!(rep1.previous_text, "Draft Title");
        assert_eq!(rep1.new_text, "Final Title");
        assert!(u1.contains(r#"<w:dataBinding w:xpath="/root/title"/>"#));
        assert!(
            u1.contains(r#"<w:rPr><w:b/><w:color w:val="1F4E79"/></w:rPr><w:t>Final Title</w:t>"#)
        );

        // Locked SDT must refuse without force
        let err_locked =
            sdt_set(&u1, &SdtSelector::Id("102".into()), "Unlocked Edit", false).unwrap_err();
        assert!(err_locked.to_string().contains("locked"));

        // Citation SDT must refuse without force
        let err_cite = sdt_set(&u1, &SdtSelector::Index(2), "Overwrite", false).unwrap_err();
        assert!(err_cite.to_string().contains("citation"));

        // Force update on locked block-level SDT preserves <w:pPr> and <w:sdtPr>
        let (u2, rep2) = sdt_set(&u1, &SdtSelector::Id("102".into()), "Forced Edit", true).unwrap();
        assert!(rep2.forced);
        assert!(u2.contains(r#"<w:pPr><w:pStyle w:val="BodyText"/></w:pPr>"#));
        assert!(u2.contains("Forced Edit"));
        assert!(u2.contains(r#"<w:lock w:val="sdtContentLocked"/>"#));
    }

    #[test]
    fn crlf_sdt_updates_strip_carriage_returns_from_wt() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:sdt><w:sdtPr><w:alias w:val="InlineBox"/><w:id w:val="1"/><w:text/></w:sdtPr><w:sdtContent><w:r><w:t>Old</w:t></w:r></w:sdtContent></w:sdt></w:p>"#,
            r#"<w:sdt><w:sdtPr><w:alias w:val="BlockBox"/><w:id w:val="2"/><w:richText/></w:sdtPr><w:sdtContent><w:p><w:r><w:t>OldP</w:t></w:r></w:p></w:sdtContent></w:sdt>"#,
            r#"</w:body></w:document>"#,
        );
        let (u1, _) = sdt_set(doc, &SdtSelector::Id("1".into()), "Single\r", false).unwrap();
        assert!(!u1.contains('\r'));
        assert!(u1.contains("<w:t>Single</w:t>"));

        let (u2, _) = sdt_set(&u1, &SdtSelector::Id("1".into()), "One\r\nTwo\r", false).unwrap();
        assert!(!u2.contains('\r'));
        assert!(u2.contains("<w:t>One</w:t>"));
        assert!(u2.contains("<w:t>Two</w:t>"));

        let (u3, _) =
            sdt_set(&u2, &SdtSelector::Id("2".into()), "Para1\r\nPara2\r", false).unwrap();
        assert!(!u3.contains('\r'));
        assert!(u3.contains("<w:t>Para1</w:t>"));
        assert!(u3.contains("<w:t>Para2</w:t>"));
    }
}
