use std::collections::{HashMap, HashSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, decode_attr_value, escape_xml_attr, escape_xml_text,
    extract_editable_clusters_with_context, space_preserve_attr, verify_well_formed_xml,
};

use crate::ReviewError;
use crate::edit::{ParaSelector, resolve_paragraph};
use crate::sanitize::{classify_dangerous_rel_uri_for_mode, scan_tag_attributes};

const HYPERLINK_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink";

/// A single `<w:hyperlink>` parsed from `word/document.xml` and enriched with
/// target metadata from `word/_rels/document.xml.rels`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HyperlinkItem {
    pub index: usize,
    #[serde(default)]
    pub r_id: Option<String>,
    #[serde(default)]
    pub anchor: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub target_mode: Option<String>,
    pub text: String,
    #[serde(default)]
    pub para_idx: Option<usize>,
    pub broken: bool,
}

/// A `<w:hyperlink r:id="...">` whose relationship is missing or invalid in `document.xml.rels`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokenHyperlink {
    pub index: usize,
    pub r_id: String,
    pub text: String,
    #[serde(default)]
    pub para_idx: Option<usize>,
    pub reason: String,
}

/// Output returned after inserting an external hyperlink.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddHyperlinkResult {
    pub r_id: String,
    pub url: String,
    pub para_idx: usize,
    pub target_text: String,
    pub updated_doc_xml: String,
    pub updated_rels_xml: String,
}

/// Output returned by [`add_hyperlink_into_patches`] containing the updated `.rels` XML
/// while document hyperlink patches are appended into a caller-supplied [`PatchSet`].
#[derive(Debug, Clone)]
pub struct AddHyperlinkPatchResult {
    pub r_id: String,
    pub url: String,
    pub para_idx: usize,
    pub target_text: String,
    pub updated_rels_xml: String,
}

/// Options for atomically updating an existing external hyperlink's target URL in `.rels`
/// and (when requested or auto-matched) its visible display text in the owner part XML.
#[derive(Debug, Clone)]
pub struct UpdateHyperlinkOptions<'a> {
    pub old_url: Option<&'a str>,
    pub r_id: Option<&'a str>,
    pub new_url: &'a str,
    pub update_text: bool,
    pub new_text: Option<&'a str>,
}

/// Output returned after updating one or more external hyperlinks in a part and its `.rels`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateHyperlinkResult {
    pub matched_r_ids: Vec<String>,
    pub old_urls: Vec<String>,
    pub new_url: String,
    pub rels_updated: usize,
    pub hyperlinks_matched: usize,
    pub text_updated: usize,
    pub updated_doc_xml: String,
    pub updated_rels_xml: String,
}

#[derive(Debug, Clone)]
struct RelEntry {
    target: String,
    target_mode: Option<String>,
    rel_type: Option<String>,
}

/// Lists all `<w:hyperlink>` elements in `word/document.xml`, resolving external targets
/// from `word/_rels/document.xml.rels`.
pub fn list_hyperlinks(doc_xml: &str, rels_xml: &str) -> Result<Vec<HyperlinkItem>, ReviewError> {
    let rels = parse_rels_map(rels_xml)?;
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    let mut items = Vec::new();
    let mut next_para_idx = 0usize;
    let mut para_stack: Vec<usize> = Vec::new();
    let mut fallback_depth = 0usize;
    let mut outer_del_depth = 0usize;
    let mut in_t = false;

    struct ActiveLink {
        index: usize,
        r_id: Option<String>,
        anchor: Option<String>,
        para_idx: Option<usize>,
        text: String,
        nested_hyperlink_depth: usize,
        del_depth: usize,
        txbx_depth: usize,
    }
    let mut active: Option<ActiveLink> = None;

    let finalize = |link: ActiveLink, items: &mut Vec<HyperlinkItem>| {
        let (url, target_mode, broken) = if let Some(ref rid) = link.r_id {
            if rid.trim().is_empty() {
                (None, None, true)
            } else if let Some(entry) = rels.get(rid) {
                let empty_target = entry.target.trim().is_empty();
                let non_hyperlink_type = entry
                    .rel_type
                    .as_deref()
                    .is_some_and(|t| !t.trim().is_empty() && !t.trim().ends_with("/hyperlink"));
                (
                    Some(entry.target.clone()),
                    entry.target_mode.clone(),
                    empty_target || non_hyperlink_type,
                )
            } else {
                (None, None, true)
            }
        } else {
            let missing_anchor = link.anchor.as_deref().is_none_or(|a| a.trim().is_empty());
            (None, None, missing_anchor)
        };

        items.push(HyperlinkItem {
            index: link.index,
            r_id: link.r_id,
            anchor: link.anchor,
            url,
            target_mode,
            text: link.text,
            para_idx: link.para_idx,
            broken,
        });
    };

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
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
                        let idx = next_para_idx;
                        next_para_idx += 1;
                        para_stack.push(idx);
                    }
                    "w:del" | "w:moveFrom" => {
                        if let Some(ref mut link) = active {
                            link.del_depth += 1;
                        } else {
                            outer_del_depth += 1;
                        }
                    }
                    "w:txbxContent" => {
                        if let Some(ref mut link) = active {
                            link.txbx_depth += 1;
                        }
                    }
                    "w:hyperlink" => {
                        if let Some(ref mut link) = active {
                            link.nested_hyperlink_depth += 1;
                        } else {
                            let (r_id, anchor) = extract_hyperlink_attrs(e);
                            active = Some(ActiveLink {
                                index: items.len(),
                                r_id,
                                anchor,
                                para_idx: para_stack.last().copied(),
                                text: String::new(),
                                nested_hyperlink_depth: 0,
                                del_depth: outer_del_depth,
                                txbx_depth: 0,
                            });
                        }
                    }
                    "w:t" => {
                        if let Some(ref link) = active
                            && link.del_depth == 0
                            && link.txbx_depth == 0
                            && link.nested_hyperlink_depth == 0
                        {
                            in_t = true;
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    "w:p" => next_para_idx += 1,
                    "w:hyperlink" if active.is_none() => {
                        let (r_id, anchor) = extract_hyperlink_attrs(e);
                        finalize(
                            ActiveLink {
                                index: items.len(),
                                r_id,
                                anchor,
                                para_idx: para_stack.last().copied(),
                                text: String::new(),
                                nested_hyperlink_depth: 0,
                                del_depth: outer_del_depth,
                                txbx_depth: 0,
                            },
                            &mut items,
                        );
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(ref e)) if in_t => {
                if let Some(ref mut link) = active {
                    link.text.push_str(&e.xml10_content());
                }
            }
            Ok(Event::GeneralRef(ref e)) if in_t => {
                if let Some(ref mut link) = active
                    && let Ok(t) = wordx_span::decode_general_ref(e)
                {
                    link.text.push_str(&t);
                }
            }
            Ok(Event::End(ref e)) => {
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
                    "w:t" => in_t = false,
                    "w:del" | "w:moveFrom" => {
                        if let Some(ref mut link) = active {
                            link.del_depth = link.del_depth.saturating_sub(1);
                        } else {
                            outer_del_depth = outer_del_depth.saturating_sub(1);
                        }
                    }
                    "w:txbxContent" => {
                        if let Some(ref mut link) = active {
                            link.txbx_depth = link.txbx_depth.saturating_sub(1);
                        }
                    }
                    "w:hyperlink" => {
                        if let Some(ref mut link) = active {
                            if link.nested_hyperlink_depth > 0 {
                                link.nested_hyperlink_depth -= 1;
                            } else if let Some(finished) = active.take() {
                                finalize(finished, &mut items);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    Ok(items)
}

/// Appends hyperlink patches into `patches` without reparsing `doc_xml`, returning
/// the updated `.rels` XML and allocated relationship ID.
#[allow(clippy::too_many_arguments)]
pub fn add_hyperlink_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    rels_xml: &str,
    selector: &ParaSelector,
    target_text: &str,
    url: &str,
    patches: &mut PatchSet,
    next_rel_id: Option<&mut usize>,
    next_rev_id: &mut u64,
) -> Result<AddHyperlinkPatchResult, ReviewError> {
    if target_text.is_empty() {
        return Err(ReviewError::Edit("target_text cannot be empty".into()));
    }
    if url.trim().is_empty() {
        return Err(ReviewError::Edit("hyperlink URL cannot be empty".into()));
    }
    validate_external_hyperlink_url(url)?;

    let para = resolve_paragraph(index, selector)?;
    let existing_links = collect_hyperlink_spans(doc_xml, para.span)?;

    let clusters = extract_editable_clusters_with_context(
        doc_xml,
        para.span,
        false,
        index.incoming_complex_fields(para.span.start),
    )?;
    let mut matched = None;
    let mut saw_nested_match = false;
    for c in &clusters {
        let mut search_from = 0usize;
        while let Some(rel_pos) = c.combined_text[search_from..].find(target_text) {
            let m_start = search_from + rel_pos;
            let m_end = m_start + target_text.len();

            let run_offsets = crate::track::cluster_run_offsets(c);
            let (first_idx, last_idx, match_span) =
                crate::track::cluster_match_bounds(c, &run_offsets, m_start, m_end);
            let span_start = match_span.start;
            let span_end = match_span.end;

            let inside_existing = existing_links
                .iter()
                .any(|sp| span_start >= sp.start && span_end <= sp.end);
            if inside_existing {
                saw_nested_match = true;
                let step = c.combined_text[m_start..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
                search_from = m_start + step;
                continue;
            }

            matched = Some((c, run_offsets, first_idx, last_idx, m_start, m_end));
            break;
        }
        if matched.is_some() {
            break;
        }
    }

    let (cluster, run_offsets, first_idx, last_idx, m_start, m_end) = matched.ok_or_else(|| {
        if saw_nested_match {
            ReviewError::Edit(format!(
                "target '{target_text}' in p{} is already inside a <w:hyperlink>",
                para.index
            ))
        } else {
            ReviewError::Edit(format!(
                "hyperlink target '{target_text}' not found in p{}",
                para.index
            ))
        }
    })?;

    let (updated_rels_xml, r_id) =
        append_external_hyperlink_rel_with_id(rels_xml, url, next_rel_id)?;

    let mid = &cluster.combined_text[m_start..m_end];
    let lead_xml = crate::track::emit_cluster_slice(
        cluster,
        &run_offsets,
        run_offsets[first_idx].0,
        m_start,
        false,
    );
    let mid_runs_xml = crate::track::emit_cluster_slice_with(
        cluster,
        &run_offsets,
        m_start,
        m_end,
        false,
        |rpr| Some(std::borrow::Cow::Owned(inject_hyperlink_style(rpr))),
    );
    let tail_xml = crate::track::emit_cluster_slice(
        cluster,
        &run_offsets,
        m_end,
        run_offsets[last_idx].1,
        false,
    );

    let (span, rebuilt) = if let Some(ref ins) = cluster.ins_wrapper {
        let mut alloc_id = || {
            let id = *next_rev_id;
            *next_rev_id = next_rev_id.saturating_add(1);
            id
        };
        let at_ins_start = lead_xml.is_empty()
            && cluster.runs[first_idx].run_span.start == ins.ins_span.start + ins.open_tag.len();
        let inner_ins_open = if at_ins_start {
            ins.open_tag.clone()
        } else {
            crate::track::reopen_ins_tag_with_id(&ins.open_tag, alloc_id())
        };
        let hyperlink_xml = format!(
            r#"<w:hyperlink r:id="{}">{inner_ins_open}{mid_runs_xml}</w:ins></w:hyperlink>"#,
            escape_xml_attr(&r_id),
        );
        crate::track::wrap_split_ins_single_replacement(
            ins,
            cluster.runs[first_idx].run_span.start,
            cluster.runs[last_idx].run_span.end,
            &lead_xml,
            &hyperlink_xml,
            &tail_xml,
            alloc_id,
        )
    } else {
        let span = ByteSpan {
            start: cluster.runs[first_idx].run_span.start,
            end: cluster.runs[last_idx].run_span.end,
        };
        let mut rebuilt = String::new();
        rebuilt.push_str(&lead_xml);
        rebuilt.push_str(&format!(
            r#"<w:hyperlink r:id="{}">{mid_runs_xml}</w:hyperlink>"#,
            escape_xml_attr(&r_id),
        ));
        rebuilt.push_str(&tail_xml);
        (span, rebuilt)
    };

    patches.replace(span, rebuilt);

    Ok(AddHyperlinkPatchResult {
        r_id,
        url: url.to_string(),
        para_idx: para.index,
        target_text: mid.to_string(),
        updated_rels_xml,
    })
}

/// Inserts an external `<Relationship TargetMode="External">` into `rels_xml` and wraps
/// `target_text` in `<w:hyperlink r:id="...">` with `Hyperlink` character style via `PatchSet`.
pub fn add_hyperlink(
    doc_xml: &str,
    rels_xml: &str,
    selector: &ParaSelector,
    target_text: &str,
    url: &str,
) -> Result<AddHyperlinkResult, ReviewError> {
    if target_text.is_empty() {
        return Err(ReviewError::Edit("target_text cannot be empty".into()));
    }
    if url.trim().is_empty() {
        return Err(ReviewError::Edit("hyperlink URL cannot be empty".into()));
    }
    validate_external_hyperlink_url(url)?;

    let index = DocumentIndex::parse(doc_xml)?;
    let mut doc_patches = PatchSet::new();
    let mut next_rev_id = index.revision_stats.max_id.saturating_add(1);
    let res = add_hyperlink_into_patches(
        doc_xml,
        &index,
        rels_xml,
        selector,
        target_text,
        url,
        &mut doc_patches,
        None,
        &mut next_rev_id,
    )?;
    let updated_doc_xml = doc_patches.apply(doc_xml)?;

    Ok(AddHyperlinkResult {
        r_id: res.r_id,
        url: res.url,
        para_idx: res.para_idx,
        target_text: res.target_text,
        updated_doc_xml,
        updated_rels_xml: res.updated_rels_xml,
    })
}

pub(crate) fn validate_external_hyperlink_url(url: &str) -> Result<(), ReviewError> {
    if url.is_empty() || url.trim().is_empty() {
        return Err(ReviewError::Edit("new_url cannot be empty".into()));
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ReviewError::Edit(
            "new_url must not contain whitespace or control characters".into(),
        ));
    }
    if let Some(scheme) = classify_dangerous_rel_uri_for_mode(url, true) {
        return Err(ReviewError::Edit(format!(
            "unsafe hyperlink URL scheme rejected: {scheme}"
        )));
    }
    Ok(())
}

/// Atomically updates external hyperlink `<Relationship ... TargetMode="External"/>` targets
/// in a part's `.rels` XML via surgical `PatchSet` replacement, and updates visible `<w:t>`
/// display text inside matching `<w:hyperlink r:id="...">` blocks when requested (`update_text`
/// or `new_text`) or automatically when the trimmed display text matches the old target URL.
pub fn update_hyperlink(
    doc_xml: &str,
    rels_xml: &str,
    opts: &UpdateHyperlinkOptions<'_>,
) -> Result<UpdateHyperlinkResult, ReviewError> {
    let old_url = match opts.old_url {
        Some(raw) => {
            if raw.trim().is_empty() {
                return Err(ReviewError::Edit("old_url cannot be empty".into()));
            }
            Some(raw)
        }
        None => None,
    };
    let r_id = match opts.r_id {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(ReviewError::Edit("r_id cannot be empty".into()));
            }
            Some(trimmed)
        }
        None => None,
    };
    if old_url.is_none() && r_id.is_none() {
        return Err(ReviewError::Edit(
            "update_hyperlink requires at least one selector (--old-url or --r-id)".into(),
        ));
    }
    validate_external_hyperlink_url(opts.new_url)?;
    if let Some(nt) = opts.new_text
        && nt.is_empty()
    {
        return Err(ReviewError::Edit("new_text cannot be empty".into()));
    }

    let mut reader = Reader::from_str(rels_xml);
    reader.config_mut().trim_text(false);

    let mut rels_patches = PatchSet::new();
    let mut matched_rels: HashMap<String, String> = HashMap::new();
    let mut matched_r_ids: Vec<String> = Vec::new();
    let mut old_urls: Vec<String> = Vec::new();
    let mut non_hyperlink_rid_hit = false;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e)
                if e.local_name().as_ref() == "Relationship" =>
            {
                let mut id = None;
                let mut rel_type = None;
                let mut target = None;
                let mut target_mode = None;
                for attr in e.attributes().flatten() {
                    let val = decode_attr_value(&attr)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| attr.value.to_string());
                    match attr.key.as_ref() {
                        "Id" => id = Some(val),
                        "Type" => rel_type = Some(val),
                        "Target" => target = Some(val),
                        "TargetMode" => target_mode = Some(val),
                        _ => {}
                    }
                }

                let rid_matches = r_id.is_none_or(|want| id.as_deref() == Some(want));
                let target_matches = old_url.is_none_or(|want| target.as_deref() == Some(want));

                let is_external_hyperlink = rel_type.as_deref().map(str::trim)
                    == Some(HYPERLINK_REL_TYPE)
                    && target_mode
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|m| m.eq_ignore_ascii_case("External"));

                if !is_external_hyperlink {
                    if r_id.is_some() && rid_matches {
                        non_hyperlink_rid_hit = true;
                    }
                    continue;
                }

                if !(rid_matches && target_matches) {
                    continue;
                }

                let (Some(id_str), Some(old_target_str)) = (id, target) else {
                    continue;
                };

                let raw_slice = &rels_xml[ev_start..ev_end];
                let lt_rel = raw_slice.find('<').unwrap_or(0);
                let tag = &raw_slice[lt_rel..];
                let Some(target_attr) = scan_tag_attributes(tag)
                    .into_iter()
                    .find(|a| a.name == "Target")
                else {
                    return Err(ReviewError::Xml(format!(
                        "relationship '{id_str}' is missing a patchable Target attribute"
                    )));
                };

                let mut escaped = escape_xml_attr(opts.new_url);
                if tag.as_bytes().get(target_attr.val_start.saturating_sub(1)) == Some(&b'\'') {
                    escaped = escaped.replace('\'', "&apos;");
                }

                rels_patches.replace(
                    ByteSpan {
                        start: ev_start + lt_rel + target_attr.val_start,
                        end: ev_start + lt_rel + target_attr.val_end,
                    },
                    escaped,
                );
                matched_rels.insert(id_str.clone(), old_target_str.clone());
                matched_r_ids.push(id_str);
                old_urls.push(old_target_str);
            }
            _ => {}
        }
    }

    if matched_r_ids.is_empty() {
        if non_hyperlink_rid_hit && let Some(want_rid) = r_id {
            return Err(ReviewError::Edit(format!(
                "relationship '{want_rid}' is not an external hyperlink relationship"
            )));
        }
        let selector_desc = match (r_id, old_url) {
            (Some(rid), Some(u)) => format!("r_id='{rid}' and old_url='{u}'"),
            (Some(rid), None) => format!("r_id='{rid}'"),
            (None, Some(u)) => format!("old_url='{u}'"),
            (None, None) => unreachable!(),
        };
        return Err(ReviewError::Edit(format!(
            "no matching external hyperlink relationship found for {selector_desc}"
        )));
    }

    let updated_rels_xml = rels_patches.apply(rels_xml)?;
    let (doc_patches, hyperlinks_matched, text_updated) = collect_hyperlink_text_patches(
        doc_xml,
        &matched_rels,
        opts.new_url,
        opts.update_text,
        opts.new_text,
    )?;
    let updated_doc_xml = if doc_patches.is_empty() {
        doc_xml.to_string()
    } else {
        doc_patches.apply(doc_xml)?
    };

    Ok(UpdateHyperlinkResult {
        rels_updated: matched_r_ids.len(),
        matched_r_ids,
        old_urls,
        new_url: opts.new_url.to_string(),
        hyperlinks_matched,
        text_updated,
        updated_doc_xml,
        updated_rels_xml,
    })
}

struct HyperlinkTextSlot {
    t_span: ByteSpan,
    run_idx: Option<usize>,
    is_non_whitespace: bool,
}

struct HyperlinkRunInfo {
    run_span: ByteSpan,
    is_pure_text_run: bool,
}

struct ActiveMatchedHyperlink {
    old_target: String,
    nested_hyperlink_depth: usize,
    combined_text: String,
    text_slots: Vec<HyperlinkTextSlot>,
    runs: Vec<HyperlinkRunInfo>,
    del_depth: usize,
    txbx_depth: usize,
    math_depth: usize,
    field_depth: usize,
    active_run_idx: Option<usize>,
    active_t_start: Option<usize>,
    active_t_text: String,
    in_rpr_depth: usize,
}

impl ActiveMatchedHyperlink {
    fn new(old_target: String, del_depth: usize) -> Self {
        Self {
            old_target,
            nested_hyperlink_depth: 0,
            combined_text: String::new(),
            text_slots: Vec::new(),
            runs: Vec::new(),
            del_depth,
            txbx_depth: 0,
            math_depth: 0,
            field_depth: 0,
            active_run_idx: None,
            active_t_start: None,
            active_t_text: String::new(),
            in_rpr_depth: 0,
        }
    }

    #[inline]
    fn is_live_content(&self) -> bool {
        self.del_depth == 0
            && self.txbx_depth == 0
            && self.math_depth == 0
            && self.nested_hyperlink_depth == 0
    }
}

fn extract_fld_char_type(e: &quick_xml::events::BytesStart<'_>) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == "w:fldCharType" {
            let val = decode_attr_value(&attr)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| attr.value.to_string());
            return Some(val);
        }
    }
    None
}

fn finalize_matched_hyperlink(
    h: ActiveMatchedHyperlink,
    new_url: &str,
    update_text: bool,
    new_text: Option<&str>,
    doc_patches: &mut PatchSet,
    hyperlinks_matched: &mut usize,
    text_updated: &mut usize,
) {
    *hyperlinks_matched += 1;
    if h.text_slots.is_empty() {
        return;
    }

    let trimmed = h.combined_text.trim();
    let matches_old_target = !h.old_target.is_empty() && trimmed == h.old_target.trim();
    let target_replacement = if let Some(explicit) = new_text {
        Some(explicit.to_string())
    } else if matches_old_target {
        let lead_len = h.combined_text.len() - h.combined_text.trim_start().len();
        let trail_len = h.combined_text.len() - h.combined_text.trim_end().len();
        let lead_ws = &h.combined_text[..lead_len];
        let trail_ws = &h.combined_text[h.combined_text.len() - trail_len..];
        Some(format!("{lead_ws}{new_url}{trail_ws}"))
    } else if update_text {
        Some(new_url.to_string())
    } else {
        None
    };

    let Some(replacement) = target_replacement else {
        return;
    };
    if h.combined_text == replacement {
        return;
    }

    let anchor_idx = h
        .text_slots
        .iter()
        .position(|s| s.is_non_whitespace)
        .unwrap_or(0);
    let anchor_slot = &h.text_slots[anchor_idx];
    let anchor_run_idx = anchor_slot.run_idx;

    doc_patches.replace(
        anchor_slot.t_span,
        format!(
            "<w:t{}>{}</w:t>",
            space_preserve_attr(&replacement),
            escape_xml_text(&replacement)
        ),
    );

    let mut deleted_runs: HashSet<usize> = HashSet::new();
    for (idx, slot) in h.text_slots.iter().enumerate() {
        if idx == anchor_idx {
            continue;
        }
        if let Some(ridx) = slot.run_idx {
            if Some(ridx) != anchor_run_idx && h.runs[ridx].is_pure_text_run {
                if deleted_runs.insert(ridx) {
                    doc_patches.delete(h.runs[ridx].run_span);
                }
            } else {
                doc_patches.delete(slot.t_span);
            }
        } else {
            doc_patches.delete(slot.t_span);
        }
    }
    *text_updated += 1;
}

fn collect_hyperlink_text_patches(
    doc_xml: &str,
    matched_rels: &HashMap<String, String>,
    new_url: &str,
    update_text: bool,
    new_text: Option<&str>,
) -> Result<(PatchSet, usize, usize), ReviewError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    let mut doc_patches = PatchSet::new();
    let mut hyperlinks_matched = 0usize;
    let mut text_updated = 0usize;
    let mut fallback_depth = 0usize;
    let mut outer_del_depth = 0usize;
    let mut active: Option<ActiveMatchedHyperlink> = None;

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
                if let Some(ref mut h) = active {
                    match qn.as_ref() {
                        "w:hyperlink" => h.nested_hyperlink_depth += 1,
                        "w:del" | "w:moveFrom" => h.del_depth += 1,
                        "w:txbxContent" => h.txbx_depth += 1,
                        "m:oMath" | "m:oMathPara" => h.math_depth += 1,
                        "w:r" if h.is_live_content() && h.active_run_idx.is_none() => {
                            let ridx = h.runs.len();
                            h.runs.push(HyperlinkRunInfo {
                                run_span: ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                is_pure_text_run: h.field_depth == 0,
                            });
                            h.active_run_idx = Some(ridx);
                        }
                        "w:rPr" if h.active_run_idx.is_some() => {
                            h.in_rpr_depth += 1;
                        }
                        _ if h.active_run_idx.is_some() && h.in_rpr_depth > 0 => {}
                        "w:t"
                            if h.is_live_content()
                                && h.field_depth == 0
                                && h.active_t_start.is_none() =>
                        {
                            h.active_t_start = Some(ev_start);
                            h.active_t_text.clear();
                        }
                        "w:fldChar" if h.is_live_content() => {
                            if let Some(ft) = extract_fld_char_type(e) {
                                if ft == "begin" {
                                    h.field_depth += 1;
                                } else if ft == "end" {
                                    h.field_depth = h.field_depth.saturating_sub(1);
                                }
                            }
                            if let Some(ridx) = h.active_run_idx {
                                h.runs[ridx].is_pure_text_run = false;
                            }
                        }
                        _ => {
                            if h.is_live_content()
                                && let Some(ridx) = h.active_run_idx
                            {
                                h.runs[ridx].is_pure_text_run = false;
                            }
                        }
                    }
                } else {
                    match qn.as_ref() {
                        "w:del" | "w:moveFrom" => outer_del_depth += 1,
                        "w:hyperlink" => {
                            let (r_id, _) = extract_hyperlink_attrs(e);
                            if let Some(rid) = r_id
                                && let Some(old_target) = matched_rels.get(&rid)
                            {
                                active = Some(ActiveMatchedHyperlink::new(
                                    old_target.clone(),
                                    outer_del_depth,
                                ));
                            }
                        }
                        _ => {}
                    }
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 {
                    continue;
                }
                let qn = e.name();
                if let Some(ref mut h) = active {
                    match qn.as_ref() {
                        "w:fldChar" if h.is_live_content() => {
                            if let Some(ft) = extract_fld_char_type(e) {
                                if ft == "begin" {
                                    h.field_depth += 1;
                                } else if ft == "end" {
                                    h.field_depth = h.field_depth.saturating_sub(1);
                                }
                            }
                            if let Some(ridx) = h.active_run_idx {
                                h.runs[ridx].is_pure_text_run = false;
                            }
                        }
                        "w:rPr" if h.active_run_idx.is_some() => {}
                        _ if h.active_run_idx.is_some() && h.in_rpr_depth > 0 => {}
                        "w:t" if h.is_live_content() && h.field_depth == 0 => {
                            h.text_slots.push(HyperlinkTextSlot {
                                t_span: ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                run_idx: h.active_run_idx,
                                is_non_whitespace: false,
                            });
                        }
                        _ => {
                            if h.is_live_content()
                                && let Some(ridx) = h.active_run_idx
                            {
                                h.runs[ridx].is_pure_text_run = false;
                            }
                        }
                    }
                } else if qn.as_ref() == "w:hyperlink" {
                    let (r_id, _) = extract_hyperlink_attrs(e);
                    if let Some(rid) = r_id
                        && matched_rels.contains_key(&rid)
                    {
                        hyperlinks_matched += 1;
                    }
                }
            }
            Event::Text(ref e) => {
                if fallback_depth == 0
                    && let Some(ref mut h) = active
                    && h.active_t_start.is_some()
                {
                    let content = e.xml10_content();
                    h.combined_text.push_str(&content);
                    h.active_t_text.push_str(&content);
                }
            }
            Event::GeneralRef(ref e) => {
                if fallback_depth == 0
                    && let Some(ref mut h) = active
                    && h.active_t_start.is_some()
                    && let Ok(t) = wordx_span::decode_general_ref(e)
                {
                    h.combined_text.push_str(&t);
                    h.active_t_text.push_str(&t);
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
                if let Some(ref mut h) = active {
                    match qn.as_ref() {
                        "w:del" | "w:moveFrom" => {
                            h.del_depth = h.del_depth.saturating_sub(1);
                        }
                        "w:txbxContent" => {
                            h.txbx_depth = h.txbx_depth.saturating_sub(1);
                        }
                        "m:oMath" | "m:oMathPara" => {
                            h.math_depth = h.math_depth.saturating_sub(1);
                        }
                        "w:rPr" if h.active_run_idx.is_some() => {
                            h.in_rpr_depth = h.in_rpr_depth.saturating_sub(1);
                        }
                        "w:t" => {
                            if let Some(t_start) = h.active_t_start.take() {
                                let is_non_ws = !h.active_t_text.trim().is_empty();
                                h.active_t_text.clear();
                                h.text_slots.push(HyperlinkTextSlot {
                                    t_span: ByteSpan {
                                        start: t_start,
                                        end: ev_end,
                                    },
                                    run_idx: h.active_run_idx,
                                    is_non_whitespace: is_non_ws,
                                });
                            }
                        }
                        "w:r" if h.is_live_content() => {
                            if let Some(ridx) = h.active_run_idx.take() {
                                h.runs[ridx].run_span.end = ev_end;
                            }
                            h.in_rpr_depth = 0;
                        }
                        "w:hyperlink" => {
                            if h.nested_hyperlink_depth > 0 {
                                h.nested_hyperlink_depth -= 1;
                            } else if let Some(finished) = active.take() {
                                finalize_matched_hyperlink(
                                    finished,
                                    new_url,
                                    update_text,
                                    new_text,
                                    &mut doc_patches,
                                    &mut hyperlinks_matched,
                                    &mut text_updated,
                                );
                            }
                        }
                        _ => {}
                    }
                } else if matches!(qn.as_ref(), "w:del" | "w:moveFrom") {
                    outer_del_depth = outer_del_depth.saturating_sub(1);
                }
            }
            _ => {}
        }
    }

    Ok((doc_patches, hyperlinks_matched, text_updated))
}

/// Validates every `<w:hyperlink r:id="...">` in `word/document.xml` against
/// `word/_rels/document.xml.rels`, returning all dangling or empty-target hyperlinks.
pub fn validate_hyperlinks(doc_xml: &str, rels_xml: &str) -> Vec<BrokenHyperlink> {
    let Ok(rels) = parse_rels_map(rels_xml) else {
        return Vec::new();
    };
    let Ok(items) = list_hyperlinks(doc_xml, rels_xml) else {
        return Vec::new();
    };

    let mut broken = Vec::new();
    for item in items {
        let Some(rid) = item.r_id else {
            if item.broken {
                let reason = if item.anchor.is_some() {
                    "<w:hyperlink> has an empty w:anchor attribute and no r:id".to_string()
                } else {
                    "<w:hyperlink> is missing both r:id and w:anchor attributes".to_string()
                };
                broken.push(BrokenHyperlink {
                    index: item.index,
                    r_id: String::new(),
                    text: item.text,
                    para_idx: item.para_idx,
                    reason,
                });
            }
            continue;
        };
        if rid.trim().is_empty() {
            broken.push(BrokenHyperlink {
                index: item.index,
                r_id: rid,
                text: item.text,
                para_idx: item.para_idx,
                reason: "empty r:id attribute on <w:hyperlink>".to_string(),
            });
            continue;
        }
        match rels.get(&rid) {
            None => broken.push(BrokenHyperlink {
                index: item.index,
                r_id: rid.clone(),
                text: item.text,
                para_idx: item.para_idx,
                reason: format!("relationship '{rid}' missing from word/_rels/document.xml.rels"),
            }),
            Some(entry) if entry.target.trim().is_empty() => broken.push(BrokenHyperlink {
                index: item.index,
                r_id: rid.clone(),
                text: item.text,
                para_idx: item.para_idx,
                reason: format!("relationship '{rid}' has an empty Target"),
            }),
            Some(entry)
                if entry
                    .rel_type
                    .as_deref()
                    .is_some_and(|t| !t.trim().is_empty() && !t.trim().ends_with("/hyperlink")) =>
            {
                let t = entry.rel_type.as_deref().unwrap_or_default().trim();
                broken.push(BrokenHyperlink {
                    index: item.index,
                    r_id: rid.clone(),
                    text: item.text,
                    para_idx: item.para_idx,
                    reason: format!(
                        "relationship '{rid}' has non-hyperlink Type '{t}' (cannot be referenced by <w:hyperlink>)"
                    ),
                });
            }
            _ => {}
        }
    }
    broken
}

/// Validates `<w:hyperlink>` items captured by [`crate::validate_scan::PartValidationScan`]
/// against `rels_xml`, producing identical [`BrokenHyperlink`] diagnostics to
/// [`validate_hyperlinks`] without re-parsing the XML part.
pub fn validate_hyperlinks_from_scan(
    scan: &crate::validate_scan::PartValidationScan,
    rels_xml: &str,
) -> Vec<BrokenHyperlink> {
    if scan.quick_xml_error.is_some() {
        return Vec::new();
    }
    let Ok(rels) = parse_rels_map(rels_xml) else {
        return Vec::new();
    };

    let mut broken = Vec::new();
    for item in &scan.hyperlinks {
        let Some(ref rid) = item.r_id else {
            let missing_anchor = item.anchor.as_deref().is_none_or(|a| a.trim().is_empty());
            if missing_anchor {
                let reason = if item.anchor.is_some() {
                    "<w:hyperlink> has an empty w:anchor attribute and no r:id".to_string()
                } else {
                    "<w:hyperlink> is missing both r:id and w:anchor attributes".to_string()
                };
                broken.push(BrokenHyperlink {
                    index: item.index,
                    r_id: String::new(),
                    text: item.text.clone(),
                    para_idx: item.para_idx,
                    reason,
                });
            }
            continue;
        };
        if rid.trim().is_empty() {
            broken.push(BrokenHyperlink {
                index: item.index,
                r_id: rid.clone(),
                text: item.text.clone(),
                para_idx: item.para_idx,
                reason: "empty r:id attribute on <w:hyperlink>".to_string(),
            });
            continue;
        }
        match rels.get(rid) {
            None => broken.push(BrokenHyperlink {
                index: item.index,
                r_id: rid.clone(),
                text: item.text.clone(),
                para_idx: item.para_idx,
                reason: format!("relationship '{rid}' missing from word/_rels/document.xml.rels"),
            }),
            Some(entry) if entry.target.trim().is_empty() => broken.push(BrokenHyperlink {
                index: item.index,
                r_id: rid.clone(),
                text: item.text.clone(),
                para_idx: item.para_idx,
                reason: format!("relationship '{rid}' has an empty Target"),
            }),
            Some(entry)
                if entry
                    .rel_type
                    .as_deref()
                    .is_some_and(|t| !t.trim().is_empty() && !t.trim().ends_with("/hyperlink")) =>
            {
                let t = entry.rel_type.as_deref().unwrap_or_default().trim();
                broken.push(BrokenHyperlink {
                    index: item.index,
                    r_id: rid.clone(),
                    text: item.text.clone(),
                    para_idx: item.para_idx,
                    reason: format!(
                        "relationship '{rid}' has non-hyperlink Type '{t}' (cannot be referenced by <w:hyperlink>)"
                    ),
                });
            }
            _ => {}
        }
    }
    broken
}

/// Checks pre-collected `<w:hyperlink r:id="...">` IDs against `rels_xml` and returns the
/// first non-hyperlink relationship `Type` error message, if any.
pub fn find_non_hyperlink_rel_error(hyperlink_r_ids: &[String], rels_xml: &str) -> Option<String> {
    if hyperlink_r_ids.is_empty() {
        return None;
    }
    let rels = parse_rels_map(rels_xml).ok()?;
    for rid in hyperlink_r_ids {
        if let Some(entry) = rels.get(rid)
            && let Some(t) = entry.rel_type.as_deref()
        {
            let trimmed = t.trim();
            if !trimmed.is_empty() && !trimmed.ends_with("/hyperlink") {
                return Some(format!(
                    "relationship '{rid}' has non-hyperlink Type '{trimmed}' (cannot be referenced by <w:hyperlink>)"
                ));
            }
        }
    }
    None
}

fn parse_rels_map(rels_xml: &str) -> Result<HashMap<String, RelEntry>, ReviewError> {
    let mut map = HashMap::new();
    if rels_xml.trim().is_empty() {
        return Ok(map);
    }

    let mut reader = Reader::from_str(rels_xml);
    reader.config_mut().trim_text(false);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == "Relationship" {
                    let mut id = None;
                    let mut target = None;
                    let mut target_mode = None;
                    let mut rel_type = None;
                    for attr in e.attributes().flatten() {
                        let val = attr
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| attr.value.to_string());
                        match attr.key.as_ref() {
                            "Id" => id = Some(val),
                            "Target" => target = Some(val),
                            "TargetMode" => target_mode = Some(val),
                            "Type" => rel_type = Some(val),
                            _ => {}
                        }
                    }
                    if let (Some(rid), Some(tgt)) = (id, target) {
                        map.insert(
                            rid,
                            RelEntry {
                                target: tgt,
                                target_mode,
                                rel_type,
                            },
                        );
                    }
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }
    Ok(map)
}

/// Scans a `.rels` XML payload and returns the highest numeric `rIdN` value present (or 0).
pub fn max_rel_id_in_rels(rels_xml: &str) -> Result<usize, ReviewError> {
    if rels_xml.trim().is_empty() {
        return Ok(0);
    }
    let mut reader = Reader::from_str(rels_xml);
    reader.config_mut().trim_text(false);
    let mut max_id = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == "Relationship" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "Id" {
                            let val = attr.value.as_ref();
                            if let Some(num) = val.strip_prefix("rId").and_then(|s| s.parse().ok())
                            {
                                max_id = max_id.max(num);
                            }
                        }
                    }
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }
    Ok(max_id)
}

fn append_external_hyperlink_rel_with_id(
    rels_xml: &str,
    url: &str,
    next_rel_id: Option<&mut usize>,
) -> Result<(String, String), ReviewError> {
    if rels_xml.trim().is_empty() {
        let num = match next_rel_id {
            Some(counter) => {
                let id = (*counter).max(1);
                *counter = id + 1;
                id
            }
            None => 1,
        };
        let r_id = format!("rId{num}");
        let created = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="{r_id}" Type="{HYPERLINK_REL_TYPE}" Target="{}" TargetMode="External"/></Relationships>"#,
            escape_xml_attr(url)
        );
        verify_well_formed_xml(&created)?;
        return Ok((created, r_id));
    }

    let next_num = match next_rel_id {
        Some(counter) => {
            let id = (*counter).max(1);
            *counter = id + 1;
            id
        }
        None => max_rel_id_in_rels(rels_xml)? + 1,
    };

    let r_id = format!("rId{next_num}");
    let tag = format!(
        r#"<Relationship Id="{r_id}" Type="{HYPERLINK_REL_TYPE}" Target="{}" TargetMode="External"/>"#,
        escape_xml_attr(url)
    );

    let mut patches = PatchSet::new();
    if let Some(close) = rels_xml.rfind("</Relationships>") {
        patches.insert_at(close, tag);
        return Ok((patches.apply(rels_xml)?, r_id));
    }
    if let Some(open_pos) = rels_xml.find("<Relationships")
        && let Some(rel_end) = rels_xml[open_pos..].find("/>")
    {
        let slash_pos = open_pos + rel_end;
        patches.replace(
            ByteSpan {
                start: slash_pos,
                end: slash_pos + 2,
            },
            format!(">{tag}</Relationships>"),
        );
        return Ok((patches.apply(rels_xml)?, r_id));
    }
    Err(ReviewError::Xml(
        "missing </Relationships> in word/_rels/document.xml.rels".into(),
    ))
}

fn extract_hyperlink_attrs(
    e: &quick_xml::events::BytesStart<'_>,
) -> (Option<String>, Option<String>) {
    let mut r_id = None;
    let mut anchor = None;
    for attr in e.attributes().flatten() {
        let val = attr
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| attr.value.to_string());
        match attr.key.as_ref() {
            "r:id" => r_id = Some(val),
            "w:anchor" => anchor = Some(val),
            _ => {}
        }
    }
    (r_id, anchor)
}

fn collect_hyperlink_spans(
    doc_xml: &str,
    para_span: ByteSpan,
) -> Result<Vec<ByteSpan>, ReviewError> {
    let base = para_span.start;
    let p_xml = para_span.slice(doc_xml);
    let mut reader = Reader::from_str(p_xml);
    reader.config_mut().trim_text(false);

    let mut spans = Vec::new();
    let mut start_stack: Vec<usize> = Vec::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.name().as_ref() == "w:hyperlink" => {
                start_stack.push(base + ev_start);
            }
            Event::Empty(ref e) if e.name().as_ref() == "w:hyperlink" => {
                spans.push(ByteSpan {
                    start: base + ev_start,
                    end: base + ev_end,
                });
            }
            Event::End(ref e) if e.name().as_ref() == "w:hyperlink" => {
                if let Some(start) = start_stack.pop() {
                    spans.push(ByteSpan {
                        start,
                        end: base + ev_end,
                    });
                }
            }
            _ => {}
        }
    }
    Ok(spans)
}

fn inject_hyperlink_style(rpr_xml: Option<&str>) -> String {
    let Some(rpr) = rpr_xml.map(str::trim).filter(|s| !s.is_empty()) else {
        return r#"<w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr>"#.to_string();
    };
    if !rpr.starts_with("<w:rPr") {
        return r#"<w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr>"#.to_string();
    }

    let mut reader = Reader::from_str(rpr);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut pr_change_depth = 0usize;
    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(ev) => ev,
            Err(_) => break,
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Empty(ref e) if depth == 0 && e.name().as_ref() == "w:rPr" => {
                return r#"<w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr>"#.to_string();
            }
            Event::Start(ref e) => {
                depth += 1;
                if e.local_name().as_ref().ends_with("PrChange") {
                    pr_change_depth += 1;
                } else if depth == 2 && pr_change_depth == 0 && e.name().as_ref() == "w:rStyle" {
                    let mut inner_depth = depth;
                    let mut end_pos = ev_end;
                    while let Ok(inner) = reader.read_event() {
                        end_pos = reader.buffer_position() as usize;
                        match inner {
                            Event::Eof => break,
                            Event::Start(_) => inner_depth += 1,
                            Event::End(ref end_e) => {
                                if inner_depth == depth && end_e.name().as_ref() == "w:rStyle" {
                                    break;
                                }
                                inner_depth = inner_depth.saturating_sub(1);
                            }
                            _ => {}
                        }
                    }
                    let mut ps = PatchSet::new();
                    ps.replace(
                        ByteSpan {
                            start: ev_start,
                            end: end_pos,
                        },
                        r#"<w:rStyle w:val="Hyperlink"/>"#,
                    );
                    if let Ok(patched) = ps.apply(rpr) {
                        return patched;
                    }
                    break;
                }
            }
            Event::Empty(ref e)
                if depth == 1 && pr_change_depth == 0 && e.name().as_ref() == "w:rStyle" =>
            {
                let mut ps = PatchSet::new();
                ps.replace(
                    ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    },
                    r#"<w:rStyle w:val="Hyperlink"/>"#,
                );
                if let Ok(patched) = ps.apply(rpr) {
                    return patched;
                }
                break;
            }
            Event::End(ref e) => {
                if e.local_name().as_ref().ends_with("PrChange") {
                    pr_change_depth = pr_change_depth.saturating_sub(1);
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    if let Some(gt) = rpr.find('>') {
        let mut out = String::with_capacity(rpr.len() + 32);
        out.push_str(&rpr[..=gt]);
        out.push_str(r#"<w:rStyle w:val="Hyperlink"/>"#);
        out.push_str(&rpr[gt + 1..]);
        out
    } else {
        r#"<w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr>"#.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_lists_and_validates_hyperlinks() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman"/></w:rPr><w:t>Download dataset from ESGF portal today.</w:t></w:r></w:p></w:body></w:document>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;

        let res = add_hyperlink(
            doc,
            rels,
            &ParaSelector::Index(0),
            "ESGF portal",
            "https://esgf-node.llnl.gov/",
        )
        .unwrap();

        assert_eq!(res.r_id, "rId2");
        assert_eq!(res.para_idx, 0);
        assert_eq!(res.target_text, "ESGF portal");
        verify_well_formed_xml(&res.updated_doc_xml).unwrap();
        verify_well_formed_xml(&res.updated_rels_xml).unwrap();
        assert!(res.updated_rels_xml.contains(r#"Id="rId2""#));
        assert!(
            res.updated_rels_xml
                .contains(r#"Target="https://esgf-node.llnl.gov/" TargetMode="External""#)
        );
        assert!(
            res.updated_doc_xml
                .contains(r#"<w:hyperlink r:id="rId2"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/>"#)
        );

        let idx = DocumentIndex::parse(&res.updated_doc_xml).unwrap();
        assert_eq!(
            idx.paragraphs[0].final_text,
            "Download dataset from ESGF portal today."
        );

        let items = list_hyperlinks(&res.updated_doc_xml, &res.updated_rels_xml).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].r_id.as_deref(), Some("rId2"));
        assert_eq!(items[0].url.as_deref(), Some("https://esgf-node.llnl.gov/"));
        assert_eq!(items[0].target_mode.as_deref(), Some("External"));
        assert_eq!(items[0].text, "ESGF portal");
        assert!(!items[0].broken);

        assert!(validate_hyperlinks(&res.updated_doc_xml, &res.updated_rels_xml).is_empty());

        // Broken hyperlink check: missing rId99
        let broken_doc = res
            .updated_doc_xml
            .replace(r#"r:id="rId2""#, r#"r:id="rId99""#);
        let broken = validate_hyperlinks(&broken_doc, &res.updated_rels_xml);
        assert_eq!(broken.len(), 1);
        assert_eq!(broken[0].r_id, "rId99");
        assert_eq!(broken[0].text, "ESGF portal");
        assert!(broken[0].reason.contains("missing"));
    }

    #[test]
    fn rejects_wrapping_text_already_inside_hyperlink() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:hyperlink r:id="rId1"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr><w:t>existing link</w:t></w:r></w:hyperlink></w:p></w:body></w:document>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org" TargetMode="External"/></Relationships>"#;

        let err = add_hyperlink(
            doc,
            rels,
            &ParaSelector::Index(0),
            "existing link",
            "https://other.org",
        )
        .unwrap_err();
        assert!(err.to_string().contains("already inside"));
    }

    #[test]
    fn cjk_hyperlink_match_advances_on_utf8_char_boundary() {
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org" TargetMode="External"/></Relationships>"#;

        // 1. Single CJK occurrence inside existing <w:hyperlink> returns clean error (no UTF-8 panic).
        let doc_single = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:hyperlink r:id="rId1"><w:r><w:t>中文链接</w:t></w:r></w:hyperlink></w:p></w:body></w:document>"#;
        let err = add_hyperlink(
            doc_single,
            rels,
            &ParaSelector::Index(0),
            "中文链接",
            "https://other.org",
        )
        .unwrap_err();
        assert!(err.to_string().contains("already inside"));

        // 2. First CJK occurrence inside <w:hyperlink>, second unlinked occurrence succeeds.
        let doc_two = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:hyperlink r:id="rId1"><w:r><w:t>中文链接</w:t></w:r></w:hyperlink><w:r><w:t>以及另一个中文链接文本</w:t></w:r></w:p></w:body></w:document>"#;
        let res = add_hyperlink(
            doc_two,
            rels,
            &ParaSelector::Index(0),
            "中文链接",
            "https://second.org",
        )
        .unwrap();
        assert_eq!(res.r_id, "rId2");
        verify_well_formed_xml(&res.updated_doc_xml).unwrap();
        verify_well_formed_xml(&res.updated_rels_xml).unwrap();
        let idx = DocumentIndex::parse(&res.updated_doc_xml).unwrap();
        assert_eq!(
            idx.paragraphs[0].final_text,
            "中文链接以及另一个中文链接文本"
        );
        let items = list_hyperlinks(&res.updated_doc_xml, &res.updated_rels_xml).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].url.as_deref(), Some("https://example.org"));
        assert_eq!(items[1].url.as_deref(), Some("https://second.org"));
        assert_eq!(items[1].text, "中文链接");
    }

    #[test]
    fn update_hyperlink_auto_updates_url_display_text_and_preserves_rpr_verbatim() {
        // Multi-run split URL inside <w:hyperlink> with explicit Hyperlink style, font, size, and color.
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p>"#,
            r#"<w:r><w:t xml:space="preserve">Code at </w:t></w:r>"#,
            r#"<w:hyperlink r:id="rId5" w:history="1">"#,
            r#"<w:r w:rsidR="001A2B3C"><w:rPr><w:rStyle w:val="Hyperlink"/><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:color w:val="0563C1"/><w:sz w:val="24"/></w:rPr><w:t>https://example.org/</w:t></w:r>"#,
            r#"<w:r w:rsidR="004D5E6F"><w:rPr><w:rStyle w:val="Hyperlink"/><w:sz w:val="24"/></w:rPr><w:t>old-repo</w:t></w:r>"#,
            r#"</w:hyperlink>"#,
            r#"<w:r><w:t>.</w:t></w:r>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let rels = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>"#,
            r#"<Relationship Id="rId5" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/old-repo" TargetMode="External"/>"#,
            r#"</Relationships>"#
        );

        let res = update_hyperlink(
            doc,
            rels,
            &UpdateHyperlinkOptions {
                old_url: Some("https://example.org/old-repo"),
                r_id: None,
                new_url: "https://example.org/new-repo",
                update_text: false,
                new_text: None,
            },
        )
        .unwrap();

        assert_eq!(res.matched_r_ids, vec!["rId5"]);
        assert_eq!(res.old_urls, vec!["https://example.org/old-repo"]);
        assert_eq!(res.rels_updated, 1);
        assert_eq!(res.hyperlinks_matched, 1);
        assert_eq!(res.text_updated, 1);

        verify_well_formed_xml(&res.updated_doc_xml).unwrap();
        verify_well_formed_xml(&res.updated_rels_xml).unwrap();
        assert!(validate_hyperlinks(&res.updated_doc_xml, &res.updated_rels_xml).is_empty());

        // .rels Target patched surgically without altering unrelated relationships.
        assert!(
            res.updated_rels_xml
                .contains(r#"Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml""#)
        );
        assert!(
            res.updated_rels_xml
                .contains(r#"Id="rId5" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/new-repo" TargetMode="External""#)
        );

        // Existing run <w:rPr> preserved verbatim and second split run collapsed cleanly.
        assert!(res.updated_doc_xml.contains(
            r#"<w:r w:rsidR="001A2B3C"><w:rPr><w:rStyle w:val="Hyperlink"/><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:color w:val="0563C1"/><w:sz w:val="24"/></w:rPr><w:t>https://example.org/new-repo</w:t></w:r>"#
        ));
        assert!(!res.updated_doc_xml.contains("004D5E6F"));

        let items = list_hyperlinks(&res.updated_doc_xml, &res.updated_rels_xml).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].url.as_deref(),
            Some("https://example.org/new-repo")
        );
        assert_eq!(items[0].text, "https://example.org/new-repo");
        assert!(!items[0].broken);
    }

    #[test]
    fn update_hyperlink_custom_label_respects_update_text_and_new_text() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:hyperlink r:id="rId2"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/><w:sz w:val="22"/></w:rPr><w:t>Project Repository</w:t></w:r></w:hyperlink></w:p></w:body></w:document>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/old-repo" TargetMode="External"/></Relationships>"#;

        // 1. Default (update_text=false): custom label is untouched byte-for-byte.
        let keep = update_hyperlink(
            doc,
            rels,
            &UpdateHyperlinkOptions {
                old_url: Some("https://example.org/old-repo"),
                r_id: None,
                new_url: "https://example.org/new-repo",
                update_text: false,
                new_text: None,
            },
        )
        .unwrap();
        assert_eq!(keep.rels_updated, 1);
        assert_eq!(keep.hyperlinks_matched, 1);
        assert_eq!(keep.text_updated, 0);
        assert_eq!(keep.updated_doc_xml, doc);
        let items_keep = list_hyperlinks(&keep.updated_doc_xml, &keep.updated_rels_xml).unwrap();
        assert_eq!(
            items_keep[0].url.as_deref(),
            Some("https://example.org/new-repo")
        );
        assert_eq!(items_keep[0].text, "Project Repository");
        assert!(validate_hyperlinks(&keep.updated_doc_xml, &keep.updated_rels_xml).is_empty());

        // 2. update_text=true: custom label replaced with new_url while preserving <w:rPr>.
        let forced = update_hyperlink(
            doc,
            rels,
            &UpdateHyperlinkOptions {
                old_url: Some("https://example.org/old-repo"),
                r_id: None,
                new_url: "https://example.org/new-repo",
                update_text: true,
                new_text: None,
            },
        )
        .unwrap();
        assert_eq!(forced.text_updated, 1);
        assert!(forced.updated_doc_xml.contains(
            r#"<w:rPr><w:rStyle w:val="Hyperlink"/><w:sz w:val="22"/></w:rPr><w:t>https://example.org/new-repo</w:t>"#
        ));
        assert!(validate_hyperlinks(&forced.updated_doc_xml, &forced.updated_rels_xml).is_empty());

        // 3. Explicit new_text with leading/trailing whitespace adds xml:space="preserve".
        let custom = update_hyperlink(
            doc,
            rels,
            &UpdateHyperlinkOptions {
                old_url: Some("https://example.org/old-repo"),
                r_id: None,
                new_url: "https://example.org/new-repo",
                update_text: false,
                new_text: Some(" New Archive & Mirror "),
            },
        )
        .unwrap();
        assert_eq!(custom.text_updated, 1);
        assert!(
            custom
                .updated_doc_xml
                .contains(r#"<w:t xml:space="preserve"> New Archive &amp; Mirror </w:t>"#)
        );
        assert!(validate_hyperlinks(&custom.updated_doc_xml, &custom.updated_rels_xml).is_empty());
    }

    #[test]
    fn update_hyperlink_rid_selector_disambiguates_shared_old_url() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
            r#"<w:p><w:hyperlink r:id="rId3"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr><w:t>https://example.org/old-repo</w:t></w:r></w:hyperlink></w:p>"#,
            r#"<w:p><w:hyperlink r:id="rId4"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr><w:t>https://example.org/old-repo</w:t></w:r></w:hyperlink></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let rels = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/old-repo" TargetMode="External"/>"#,
            r#"<Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/old-repo" TargetMode="External"/>"#,
            r#"</Relationships>"#
        );

        let res = update_hyperlink(
            doc,
            rels,
            &UpdateHyperlinkOptions {
                old_url: Some("https://example.org/old-repo"),
                r_id: Some("rId4"),
                new_url: "https://example.org/new-repo",
                update_text: false,
                new_text: None,
            },
        )
        .unwrap();

        assert_eq!(res.matched_r_ids, vec!["rId4"]);
        assert_eq!(res.rels_updated, 1);
        assert_eq!(res.hyperlinks_matched, 1);
        assert_eq!(res.text_updated, 1);

        let items = list_hyperlinks(&res.updated_doc_xml, &res.updated_rels_xml).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].r_id.as_deref(), Some("rId3"));
        assert_eq!(
            items[0].url.as_deref(),
            Some("https://example.org/old-repo")
        );
        assert_eq!(items[0].text, "https://example.org/old-repo");
        assert_eq!(items[1].r_id.as_deref(), Some("rId4"));
        assert_eq!(
            items[1].url.as_deref(),
            Some("https://example.org/new-repo")
        );
        assert_eq!(items[1].text, "https://example.org/new-repo");
        assert!(validate_hyperlinks(&res.updated_doc_xml, &res.updated_rels_xml).is_empty());
    }

    #[test]
    fn update_hyperlink_escapes_xml_query_urls_and_handles_single_quotes() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:hyperlink r:id="rId2"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr><w:t>https://example.org/query?a=1&amp;b=2</w:t></w:r></w:hyperlink></w:p></w:body></w:document>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id='rId2' Target='https://example.org/query?a=1&amp;b=2' Type='http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink' TargetMode='External'/></Relationships>"#;

        let res = update_hyperlink(
            doc,
            rels,
            &UpdateHyperlinkOptions {
                old_url: Some("https://example.org/query?a=1&b=2"),
                r_id: None,
                new_url: "https://example.org/v2?x=10&y=20&tag='alpha'",
                update_text: false,
                new_text: None,
            },
        )
        .unwrap();

        verify_well_formed_xml(&res.updated_doc_xml).unwrap();
        verify_well_formed_xml(&res.updated_rels_xml).unwrap();
        assert!(
            res.updated_rels_xml.contains(
                "Target='https://example.org/v2?x=10&amp;y=20&amp;tag=&apos;alpha&apos;'"
            )
        );
        assert!(
            res.updated_doc_xml
                .contains("<w:t>https://example.org/v2?x=10&amp;y=20&amp;tag='alpha'</w:t>")
        );

        let items = list_hyperlinks(&res.updated_doc_xml, &res.updated_rels_xml).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].url.as_deref(),
            Some("https://example.org/v2?x=10&y=20&tag='alpha'")
        );
        assert_eq!(
            items[0].text,
            "https://example.org/v2?x=10&y=20&tag='alpha'"
        );
        assert!(validate_hyperlinks(&res.updated_doc_xml, &res.updated_rels_xml).is_empty());
    }

    #[test]
    fn update_hyperlink_works_on_header_and_footnote_parts() {
        let hdr = r#"<?xml version="1.0" encoding="UTF-8"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:p><w:hyperlink r:id="rId1"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr><w:t>https://example.org/old-header</w:t></w:r></w:hyperlink></w:p></w:hdr>"#;
        let hdr_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/old-header" TargetMode="External"/></Relationships>"#;

        let hdr_res = update_hyperlink(
            hdr,
            hdr_rels,
            &UpdateHyperlinkOptions {
                old_url: Some("https://example.org/old-header"),
                r_id: None,
                new_url: "https://example.org/new-header",
                update_text: false,
                new_text: None,
            },
        )
        .unwrap();
        assert_eq!(hdr_res.rels_updated, 1);
        assert_eq!(hdr_res.text_updated, 1);
        assert!(
            validate_hyperlinks(&hdr_res.updated_doc_xml, &hdr_res.updated_rels_xml).is_empty()
        );

        let footnotes = r#"<?xml version="1.0" encoding="UTF-8"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:footnote w:id="1"><w:p><w:hyperlink r:id="rId2"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr><w:t>Supplementary dataset</w:t></w:r></w:hyperlink></w:p></w:footnote></w:footnotes>"#;
        let fn_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/old-fn" TargetMode="External"/></Relationships>"#;

        let fn_res = update_hyperlink(
            footnotes,
            fn_rels,
            &UpdateHyperlinkOptions {
                old_url: None,
                r_id: Some("rId2"),
                new_url: "https://example.org/new-fn",
                update_text: false,
                new_text: None,
            },
        )
        .unwrap();
        assert_eq!(fn_res.rels_updated, 1);
        assert_eq!(fn_res.hyperlinks_matched, 1);
        assert_eq!(fn_res.text_updated, 0);
        assert_eq!(fn_res.updated_doc_xml, footnotes);
        assert!(
            fn_res
                .updated_rels_xml
                .contains("https://example.org/new-fn")
        );
        assert!(validate_hyperlinks(&fn_res.updated_doc_xml, &fn_res.updated_rels_xml).is_empty());
    }

    #[test]
    fn update_hyperlink_preserves_track_changes_omath_footnotes_and_zotero_fields() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body><w:p>"#,
            r#"<w:ins w:id="1" w:author="Editor" w:date="2026-01-01T00:00:00Z"><w:r><w:t xml:space="preserve">See </w:t></w:r></w:ins>"#,
            r#"<m:oMath><m:r><m:t>Q</m:t></m:r></m:oMath>"#,
            r#"<w:r><w:footnoteReference w:id="2"/></w:r>"#,
            r#"<w:hyperlink r:id="rId6"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr><w:t xml:space="preserve"> https://example.org/old-repo </w:t></w:r></w:hyperlink>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1","citationItems":[{"id":1}]} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId6" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/old-repo" TargetMode="External"/></Relationships>"#;

        let res = update_hyperlink(
            doc,
            rels,
            &UpdateHyperlinkOptions {
                old_url: Some("https://example.org/old-repo"),
                r_id: None,
                new_url: "https://example.org/new-repo",
                update_text: false,
                new_text: None,
            },
        )
        .unwrap();

        assert_eq!(res.text_updated, 1);
        assert!(
            res.updated_doc_xml
                .contains(r#"<w:t xml:space="preserve"> https://example.org/new-repo </w:t>"#)
        );
        assert!(res.updated_doc_xml.contains(r#"<w:ins w:id="1""#));
        assert!(
            res.updated_doc_xml
                .contains(r#"<m:oMath><m:r><m:t>Q</m:t></m:r></m:oMath>"#)
        );
        assert!(
            res.updated_doc_xml
                .contains(r#"<w:footnoteReference w:id="2"/>"#)
        );
        let idx = DocumentIndex::parse(&res.updated_doc_xml).unwrap();
        assert!(wordx_cite::validate_citations(&res.updated_doc_xml, &idx).is_ok());
        assert!(validate_hyperlinks(&res.updated_doc_xml, &res.updated_rels_xml).is_empty());
    }

    #[test]
    fn update_hyperlink_rejects_missing_target_invalid_selectors_and_unsafe_urls() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:hyperlink r:id="rId2"><w:r><w:t>https://example.org/old-repo</w:t></w:r></w:hyperlink></w:p></w:body></w:document>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/old-repo" TargetMode="External"/></Relationships>"#;

        // Missing selectors
        let err = update_hyperlink(
            doc,
            rels,
            &UpdateHyperlinkOptions {
                old_url: None,
                r_id: None,
                new_url: "https://example.org/new-repo",
                update_text: false,
                new_text: None,
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("selector"));

        // Non-existent URL
        let err = update_hyperlink(
            doc,
            rels,
            &UpdateHyperlinkOptions {
                old_url: Some("https://example.org/does-not-exist"),
                r_id: None,
                new_url: "https://example.org/new-repo",
                update_text: false,
                new_text: None,
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("no matching external hyperlink"));

        // Non-hyperlink rId (styles.xml)
        let err = update_hyperlink(
            doc,
            rels,
            &UpdateHyperlinkOptions {
                old_url: None,
                r_id: Some("rId1"),
                new_url: "https://example.org/new-repo",
                update_text: false,
                new_text: None,
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("not an external hyperlink"));

        // Unsafe schemes & invalid URLs
        for bad_url in [
            "",
            "   ",
            "https://example.org/with space",
            "https://example.org/with\nnewline",
            "javascript:alert(1)",
            "JaVaScRiPt:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "vbscript:msgbox(1)",
            "file:///tmp/secret",
            "search-ms:query=uri-denylist-marker",
            "ms-msdt:uri-denylist-marker",
            "mhtml:http://example.org/a.mht",
            "ms-word:ofe|u|https://example.org/a.docx",
            "shell:desktop",
            "//server/share",
            r"\\server\share",
            "../relative/\x00path.html",
            "#book\x07mark",
        ] {
            let err = update_hyperlink(
                doc,
                rels,
                &UpdateHyperlinkOptions {
                    old_url: Some("https://example.org/old-repo"),
                    r_id: None,
                    new_url: bad_url,
                    update_text: false,
                    new_text: None,
                },
            )
            .unwrap_err();
            assert!(
                !err.to_string().is_empty(),
                "expected error for bad URL '{bad_url}'"
            );
        }

        // Valid schemeless relative targets and #bookmark fragments
        for valid_url in ["../relative/path.html", "appendix.pdf", "#bookmark"] {
            let ok = update_hyperlink(
                doc,
                rels,
                &UpdateHyperlinkOptions {
                    old_url: Some("https://example.org/old-repo"),
                    r_id: None,
                    new_url: valid_url,
                    update_text: false,
                    new_text: None,
                },
            )
            .unwrap();
            assert!(
                ok.updated_rels_xml.contains(valid_url),
                "expected updated rels to contain '{valid_url}'"
            );
        }
    }

    #[test]
    fn validate_hyperlinks_flags_non_hyperlink_relationship_type() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
            r#"<w:p><w:hyperlink r:id="rId8"><w:r><w:t>Figure link</w:t></w:r></w:hyperlink></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let rels = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId8" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.png"/>"#,
            r#"</Relationships>"#,
        );
        let broken = validate_hyperlinks(doc, rels);
        assert_eq!(broken.len(), 1);
        assert_eq!(broken[0].r_id, "rId8");
        assert_eq!(
            broken[0].reason,
            "relationship 'rId8' has non-hyperlink Type 'http://schemas.openxmlformats.org/officeDocument/2006/relationships/image' (cannot be referenced by <w:hyperlink>)"
        );

        let items = list_hyperlinks(doc, rels).unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].broken);
    }

    #[test]
    fn add_hyperlink_preserves_multi_run_formatting() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p>"#,
            r#"<w:r><w:t xml:space="preserve">See </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:i/></w:rPr><w:t xml:space="preserve"> italic</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/></w:rPr><w:t xml:space="preserve"> mono</w:t></w:r>"#,
            r#"</w:p></w:body></w:document>"#,
        );
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#;

        let res = add_hyperlink(
            doc,
            rels,
            &ParaSelector::Index(0),
            "ee bold italic2 mo",
            "https://example.org/styled",
        )
        .unwrap();

        verify_well_formed_xml(&res.updated_doc_xml).unwrap();
        verify_well_formed_xml(&res.updated_rels_xml).unwrap();
        assert!(validate_hyperlinks(&res.updated_doc_xml, &res.updated_rels_xml).is_empty());
        assert!(
            res.updated_doc_xml
                .contains(r#"<w:r><w:t>S</w:t></w:r><w:hyperlink r:id="rId1">"#)
        );
        assert!(res.updated_doc_xml.contains(r#"<w:r><w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr><w:t xml:space="preserve">ee </w:t></w:r>"#));
        assert!(res.updated_doc_xml.contains(
            r#"<w:r><w:rPr><w:rStyle w:val="Hyperlink"/><w:b/></w:rPr><w:t>bold</w:t></w:r>"#
        ));
        assert!(res.updated_doc_xml.contains(r#"<w:r><w:rPr><w:rStyle w:val="Hyperlink"/><w:i/></w:rPr><w:t xml:space="preserve"> italic</w:t></w:r>"#));
        assert!(res.updated_doc_xml.contains(r#"<w:r><w:rPr><w:rStyle w:val="Hyperlink"/><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r>"#));
        assert!(res.updated_doc_xml.contains(r#"<w:r><w:rPr><w:rStyle w:val="Hyperlink"/><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/></w:rPr><w:t xml:space="preserve"> mo</w:t></w:r></w:hyperlink>"#));
        assert!(res.updated_doc_xml.contains(r#"<w:r><w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/></w:rPr><w:t>no</w:t></w:r>"#));

        let items = list_hyperlinks(&res.updated_doc_xml, &res.updated_rels_xml).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "ee bold italic2 mo");
    }

    #[test]
    fn inject_hyperlink_style_handles_whitespace_empty_and_rpr_change() {
        assert_eq!(
            inject_hyperlink_style(Some("<w:rPr />")),
            r#"<w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr>"#
        );
        let with_change = concat!(
            r#"<w:rPr><w:b/><w:rPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:rPr><w:rStyle w:val="Strong"/></w:rPr></w:rPrChange></w:rPr>"#,
        );
        let injected = inject_hyperlink_style(Some(with_change));
        verify_well_formed_xml(&injected).unwrap();
        assert!(injected.starts_with(r#"<w:rPr><w:rStyle w:val="Hyperlink"/><w:b/>"#));
        assert!(injected.contains(r#"<w:rPr><w:rStyle w:val="Strong"/></w:rPr>"#));
    }
}
