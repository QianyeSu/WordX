use std::collections::{BTreeMap, BTreeSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{ByteSpan, PatchSet, escape_xml_attr};

use crate::ReviewError;

/// Metadata extracted from `docProps/core.xml` and `docProps/app.xml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetadataReport {
    pub creator: Option<String>,
    pub last_modified_by: Option<String>,
    pub title: Option<String>,
    pub subject: Option<String>,
    pub description: Option<String>,
    pub keywords: Option<String>,
    pub category: Option<String>,
    pub content_status: Option<String>,
    pub revision: Option<String>,
    pub created: Option<String>,
    pub modified: Option<String>,
    pub company: Option<String>,
    pub manager: Option<String>,
    pub template: Option<String>,
    pub application: Option<String>,
    pub hyperlink_base: Option<String>,
    pub has_identifying_metadata: bool,
}

/// Summary of privacy sanitization applied across OOXML parts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SanitizeReport {
    pub core_fields_cleared: Vec<String>,
    pub app_fields_cleared: Vec<String>,
    pub authors_anonymized: usize,
    pub rsids_removed: usize,
    #[serde(default)]
    pub pruned_media_parts: Vec<String>,
    #[serde(default)]
    pub pruned_media_bytes: u64,
    #[serde(default)]
    pub pruned_rels: usize,
    #[serde(default)]
    pub docpr_ids_reassigned: usize,
    #[serde(default)]
    pub macros_stripped: Vec<String>,
    #[serde(default)]
    pub external_templates_stripped: usize,
    #[serde(default)]
    pub tracking_links_stripped: usize,
    #[serde(default)]
    pub dangerous_rels_stripped: usize,
    #[serde(default)]
    pub hidden_runs_stripped: usize,
    #[serde(default)]
    pub update_fields_cleared: bool,
    #[serde(default)]
    pub dirty_fields_cleared: usize,
}

/// Category of a security finding detected by [`audit_package_security`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecurityThreatKind {
    DangerousRelUri,
    ExternalTemplate,
    ExternalTrackingLink,
    MacroOrActiveX,
    OleEmbedding,
}

/// A single security finding inside a `.docx` package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityFinding {
    pub kind: SecurityThreatKind,
    pub part: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub detail: String,
}

/// Summary of security threats and benign OLE embeddings detected across package parts,
/// relationships, and `settings.xml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityAuditReport {
    pub is_clean: bool,
    pub dangerous_rel_uris: usize,
    pub external_templates: usize,
    pub external_tracking_links: usize,
    pub macro_or_activex_parts: usize,
    #[serde(default)]
    pub ole_embeddings: usize,
    pub findings: Vec<SecurityFinding>,
}

/// Result of stripping dangerous, template, tracking-link, or macro relationships from a `.rels` XML part.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecurityRelStripResult {
    pub updated_xml: String,
    pub removed_template_rels: usize,
    pub removed_tracking_rels: usize,
    pub removed_dangerous_rels: usize,
    pub removed_macro_rels: usize,
    pub removed_tracking_rids: BTreeSet<String>,
    pub removed_hyperlink_rids: BTreeSet<String>,
    pub removed_control_rids: BTreeSet<String>,
}

/// A duplicate `<wp:docPr id="..."/>` identifier found across document parts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocPrDuplicate {
    pub id: String,
    pub count: usize,
    pub parts: Vec<String>,
}

/// Result of repairing duplicate `<wp:docPr id="..."/>` identifiers across parts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocPrFixReport {
    pub total_docpr: usize,
    pub duplicates_found: Vec<DocPrDuplicate>,
    pub updated_parts: Vec<(String, String)>,
    pub reassigned_count: usize,
}

/// Summary of referenced vs. unreferenced `word/media/*` parts and orphaned media relationships.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaAuditReport {
    pub referenced_media_parts: Vec<String>,
    pub unused_media_parts: Vec<String>,
    pub unused_media_bytes: u64,
    /// `(rels_part, relationship_id, resolved_target_part)`
    pub orphaned_media_rels: Vec<(String, String, String)>,
}

pub(crate) struct ScannedAttr<'a> {
    pub(crate) name: &'a str,
    pub(crate) ws_start: usize,
    pub(crate) val_start: usize,
    pub(crate) val_end: usize,
    pub(crate) attr_end: usize,
}

pub(crate) fn scan_tag_attributes(tag: &str) -> Vec<ScannedAttr<'_>> {
    let bytes = tag.as_bytes();
    let mut attrs = Vec::new();
    if !tag.starts_with('<') || !tag.ends_with('>') {
        return attrs;
    }

    let mut i = 1usize;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/'
    {
        i += 1;
    }

    while i < bytes.len() {
        let ws_start = i;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'>' || bytes[i] == b'/' {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let name = &tag[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            break;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let quote = bytes[i];
        if quote != b'"' && quote != b'\'' {
            break;
        }
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        let val_end = i;
        if i < bytes.len() {
            i += 1;
        }
        let attr_end = i;
        attrs.push(ScannedAttr {
            name,
            ws_start,
            val_start,
            val_end,
            attr_end,
        });
    }

    attrs
}

fn non_empty_opt(s: String) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn collect_element_texts(xml: &str) -> Result<Vec<(String, String)>, ReviewError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<(String, String)> = Vec::new();
    let mut out = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                stack.push((e.name().as_ref().to_string(), String::new()));
            }
            Ok(Event::Text(ref e)) => {
                if let Some((_, buf)) = stack.last_mut() {
                    buf.push_str(&e.xml10_content());
                }
            }
            Ok(Event::CData(ref e)) => {
                if let Some((_, buf)) = stack.last_mut() {
                    buf.push_str(e.as_ref());
                }
            }
            Ok(Event::GeneralRef(ref e)) => {
                if let Some((_, buf)) = stack.last_mut() {
                    if let Ok(t) = wordx_span::decode_general_ref(e) {
                        buf.push_str(&t);
                    }
                }
            }
            Ok(Event::End(_)) => {
                if let Some((name, text)) = stack.pop() {
                    out.push((name, text));
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    Ok(out)
}

/// Inspects `docProps/core.xml` and `docProps/app.xml` and returns structured metadata fields.
pub fn inspect_metadata(
    core_xml: Option<&str>,
    app_xml: Option<&str>,
) -> Result<MetadataReport, ReviewError> {
    let mut rep = MetadataReport::default();

    if let Some(core) = core_xml {
        for (name, text) in collect_element_texts(core)? {
            let local = name.rsplit(':').next().unwrap_or(&name);
            let val = non_empty_opt(text);
            match local {
                "creator" => rep.creator = val,
                "lastModifiedBy" => rep.last_modified_by = val,
                "title" => rep.title = val,
                "subject" => rep.subject = val,
                "description" => rep.description = val,
                "keywords" => rep.keywords = val,
                "category" => rep.category = val,
                "contentStatus" => rep.content_status = val,
                "revision" => rep.revision = val,
                "created" => rep.created = val,
                "modified" => rep.modified = val,
                _ => {}
            }
        }
    }

    if let Some(app) = app_xml {
        for (name, text) in collect_element_texts(app)? {
            let local = name.rsplit(':').next().unwrap_or(&name);
            let val = non_empty_opt(text);
            match local {
                "Company" => rep.company = val,
                "Manager" => rep.manager = val,
                "Template" => rep.template = val,
                "Application" => rep.application = val,
                "HyperlinkBase" => rep.hyperlink_base = val,
                _ => {}
            }
        }
    }

    rep.has_identifying_metadata = [
        &rep.creator,
        &rep.last_modified_by,
        &rep.title,
        &rep.subject,
        &rep.description,
        &rep.keywords,
        &rep.category,
        &rep.content_status,
        &rep.company,
        &rep.manager,
        &rep.hyperlink_base,
    ]
    .iter()
    .any(|v| v.is_some());

    Ok(rep)
}

fn clear_xml_elements_by_local_name(
    xml: &str,
    target_locals: &[&str],
) -> Result<(String, Vec<String>), ReviewError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut patches = PatchSet::new();
    let mut cleared = Vec::new();
    let mut active_target: Option<(String, usize, usize)> = None; // (local_name, depth, inner_start)
    let mut depth = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                depth += 1;
                if active_target.is_none() {
                    let local_bytes = e.local_name();
                    if let Some(&matched) =
                        target_locals.iter().find(|t| **t == local_bytes.as_ref())
                    {
                        active_target = Some((matched.to_string(), depth, ev_end));
                    }
                }
            }
            Event::End(_) => {
                if let Some((local, target_depth, inner_start)) = active_target.take() {
                    if depth == target_depth {
                        if inner_start < ev_start {
                            patches.replace(
                                ByteSpan {
                                    start: inner_start,
                                    end: ev_start,
                                },
                                "",
                            );
                            cleared.push(local);
                        }
                    } else {
                        active_target = Some((local, target_depth, inner_start));
                    }
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        return Ok((xml.to_string(), cleared));
    }
    let updated = patches.apply(xml)?;
    Ok((updated, cleared))
}

fn remove_xml_elements_by_local_name(
    xml: &str,
    target_locals: &[&str],
) -> Result<(String, Vec<String>), ReviewError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut patches = PatchSet::new();
    let mut removed = Vec::new();
    let mut active_target: Option<(String, usize, usize)> = None; // (local_name, depth, elem_start)
    let mut depth = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                depth += 1;
                if active_target.is_none() {
                    let local_bytes = e.local_name();
                    if let Some(&matched) =
                        target_locals.iter().find(|t| **t == local_bytes.as_ref())
                    {
                        active_target = Some((matched.to_string(), depth, ev_start));
                    }
                }
            }
            Event::Empty(ref e) => {
                if active_target.is_none() {
                    let local_bytes = e.local_name();
                    if let Some(&matched) =
                        target_locals.iter().find(|t| **t == local_bytes.as_ref())
                    {
                        patches.delete(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                        removed.push(matched.to_string());
                    }
                }
            }
            Event::End(_) => {
                if let Some((local, target_depth, elem_start)) = active_target.take() {
                    if depth == target_depth {
                        patches.delete(ByteSpan {
                            start: elem_start,
                            end: ev_end,
                        });
                        removed.push(local);
                    } else {
                        active_target = Some((local, target_depth, elem_start));
                    }
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        return Ok((xml.to_string(), removed));
    }
    let updated = patches.apply(xml)?;
    Ok((updated, removed))
}

/// Clears personal/identifying `xsd:string` properties in `docProps/core.xml` (`creator`,
/// `lastModifiedBy`, `keywords`, `title`, `subject`, `description`, `category`,
/// `contentStatus`) and deletes non-string `xsd:dateTime` elements (`lastPrinted`)
/// using surgical byte-span patches.
pub fn sanitize_core_xml(core_xml: &str) -> Result<(String, Vec<String>), ReviewError> {
    const CORE_FIELDS: &[&str] = &[
        "creator",
        "lastModifiedBy",
        "title",
        "subject",
        "description",
        "keywords",
        "category",
        "contentStatus",
    ];
    const CORE_REMOVED_FIELDS: &[&str] = &["lastPrinted"];
    let (updated, mut cleared) = clear_xml_elements_by_local_name(core_xml, CORE_FIELDS)?;
    let (updated, removed) = remove_xml_elements_by_local_name(&updated, CORE_REMOVED_FIELDS)?;
    cleared.extend(removed);
    Ok((updated, cleared))
}

/// Clears identifying application properties in `docProps/app.xml` (`Company`,
/// `Manager`, `Template`, `HyperlinkBase`) using surgical byte-span patches.
pub fn sanitize_app_xml(app_xml: &str) -> Result<(String, Vec<String>), ReviewError> {
    const APP_FIELDS: &[&str] = &["Company", "Manager", "Template", "HyperlinkBase"];
    clear_xml_elements_by_local_name(app_xml, APP_FIELDS)
}

fn derive_initials(author: &str) -> String {
    let mut initials = String::new();
    for word in author.split_whitespace() {
        if let Some(ch) = word.chars().next() {
            for up in ch.to_uppercase() {
                initials.push(up);
            }
        }
    }
    initials
}

/// Replaces `w:author="..."` (and `w15:author="..."`) with `replacement` and
/// updates `w:initials="..."` across Track Changes / comments / people XML parts
/// using `PatchSet`.
pub fn anonymize_authors_in_xml(
    xml: &str,
    replacement: &str,
) -> Result<(String, usize), ReviewError> {
    let escaped_author = escape_xml_attr(replacement);
    let escaped_initials = escape_xml_attr(&derive_initials(replacement));

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut count = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(_) | Event::Empty(_) => {
                let tag = &xml[ev_start..ev_end];
                if !tag.contains("author") && !tag.contains("initials") {
                    continue;
                }
                for attr in scan_tag_attributes(tag) {
                    if attr.name == "w:author" || attr.name == "w15:author" {
                        patches.replace(
                            ByteSpan {
                                start: ev_start + attr.val_start,
                                end: ev_start + attr.val_end,
                            },
                            escaped_author.clone(),
                        );
                        count += 1;
                    } else if attr.name == "w:initials" {
                        patches.replace(
                            ByteSpan {
                                start: ev_start + attr.val_start,
                                end: ev_start + attr.val_end,
                            },
                            escaped_initials.clone(),
                        );
                        count += 1;
                    }
                }
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        return Ok((xml.to_string(), 0));
    }
    let updated = patches.apply(xml)?;
    Ok((updated, count))
}

/// Strips all `w:rsid*` attributes (`w:rsidR`, `w:rsidRDefault`, `w:rsidP`,
/// `w:rsidRPr`, `w:rsidTr`, `w:rsidSect`, `w:rsidDel`, etc.) cleanly via `PatchSet`.
pub fn strip_rsids_in_xml(xml: &str) -> Result<(String, usize), ReviewError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut count = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(_) | Event::Empty(_) => {
                let tag = &xml[ev_start..ev_end];
                if !tag.contains("w:rsid") {
                    continue;
                }
                for attr in scan_tag_attributes(tag) {
                    if attr.name.starts_with("w:rsid") {
                        patches.delete(ByteSpan {
                            start: ev_start + attr.ws_start,
                            end: ev_start + attr.attr_end,
                        });
                        count += 1;
                    }
                }
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        return Ok((xml.to_string(), 0));
    }
    let updated = patches.apply(xml)?;
    Ok((updated, count))
}

fn is_vanish_tag(local: &str) -> bool {
    local == "vanish" || local == "webHidden"
}

fn is_on_off_tag_enabled(e: &quick_xml::events::BytesStart<'_>) -> bool {
    for attr in e.attributes().flatten() {
        if attr.key.local_name().as_ref() == "val" {
            let val = wordx_span::decode_attr_lossy(&attr);
            return !crate::is_bytes_disabled_on_off(val.as_bytes());
        }
    }
    true
}

/// Strips active hidden-text runs (`<w:r>` with enabled `<w:vanish/>` or `<w:webHidden/>`
/// inside `<w:rPr>`) and paragraph-mark vanish tags (`<w:pPr><w:rPr><w:vanish/>`) cleanly
/// via `PatchSet`. Runs inside `<mc:Fallback>`, `<m:oMath>`, or `*PrChange` are preserved,
/// and runs holding protected elements (`<w:fldChar>`, `<w:instrText>`, `<w:drawing>`,
/// `<w:pict>`, `<w:object>`, reference markers) have only their vanish tag removed.
pub fn strip_hidden_text_in_xml(xml: &str) -> Result<(String, usize), ReviewError> {
    struct ActiveRunState {
        start: usize,
        depth: usize,
        rpr_depth: usize,
        vanish_spans: Vec<ByteSpan>,
        has_protected_child: bool,
        pending_child_patches: Vec<ByteSpan>,
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut stripped = 0usize;

    let mut depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut math_depth = 0usize;
    let mut pr_change_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut ppr_rpr_depth = 0usize;
    let mut run_stack: Vec<ActiveRunState> = Vec::new();
    // (start_byte, target_depth, attached_to_run_idx_or_none_for_ppr)
    let mut pending_vanish: Option<(usize, usize, Option<usize>)> = None;

    let mut emit_or_defer = |span: ByteSpan, run_stack: &mut Vec<ActiveRunState>| {
        if let Some(parent) = run_stack.last_mut() {
            parent.pending_child_patches.push(span);
        } else {
            patches.delete(span);
            stripped += 1;
        }
    };

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                depth += 1;
                let qname = e.name();
                let local = e.local_name();
                let local_bytes = local.as_ref();

                if qname.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                } else if matches!(qname.as_ref(), "m:oMath" | "m:oMathPara") {
                    math_depth += 1;
                    for run in &mut run_stack {
                        run.has_protected_child = true;
                    }
                } else if local_bytes.ends_with("PrChange") {
                    pr_change_depth += 1;
                }

                if qname.as_ref() == "w:pPr" {
                    ppr_depth += 1;
                } else if qname.as_ref() == "w:r" {
                    run_stack.push(ActiveRunState {
                        start: ev_start,
                        depth,
                        rpr_depth: 0,
                        vanish_spans: Vec::new(),
                        has_protected_child: false,
                        pending_child_patches: Vec::new(),
                    });
                } else if qname.as_ref() == "w:rPr" {
                    if let Some(top_run) = run_stack.last_mut() {
                        if depth == top_run.depth + 1 && top_run.rpr_depth == 0 {
                            top_run.rpr_depth = depth;
                        }
                    }
                    if ppr_depth > 0 && ppr_rpr_depth == 0 {
                        // Direct or nested inside <w:pPr>; track innermost <w:pPr><w:rPr>
                        ppr_rpr_depth = depth;
                    }
                } else if matches!(
                    qname.as_ref(),
                    "w:fldChar"
                        | "w:instrText"
                        | "w:delInstrText"
                        | "w:drawing"
                        | "w:pict"
                        | "w:object"
                        | "w:commentReference"
                        | "w:footnoteReference"
                        | "w:endnoteReference"
                ) {
                    for run in &mut run_stack {
                        run.has_protected_child = true;
                    }
                } else if is_vanish_tag(local_bytes)
                    && fallback_depth == 0
                    && math_depth == 0
                    && pr_change_depth == 0
                    && is_on_off_tag_enabled(e)
                {
                    if let Some((idx, _)) = run_stack
                        .iter()
                        .enumerate()
                        .next_back()
                        .filter(|(_, r)| r.rpr_depth > 0 && depth > r.rpr_depth)
                    {
                        pending_vanish = Some((ev_start, depth, Some(idx)));
                    } else if ppr_rpr_depth > 0 && depth > ppr_rpr_depth {
                        pending_vanish = Some((ev_start, depth, None));
                    }
                }
            }
            Event::Empty(ref e) => {
                let qname = e.name();
                let local = e.local_name();
                let local_bytes = local.as_ref();

                if matches!(
                    qname.as_ref(),
                    "w:fldChar"
                        | "w:instrText"
                        | "w:delInstrText"
                        | "w:drawing"
                        | "w:pict"
                        | "w:object"
                        | "w:commentReference"
                        | "w:footnoteReference"
                        | "w:endnoteReference"
                ) {
                    for run in &mut run_stack {
                        run.has_protected_child = true;
                    }
                } else if is_vanish_tag(local_bytes)
                    && fallback_depth == 0
                    && math_depth == 0
                    && pr_change_depth == 0
                    && is_on_off_tag_enabled(e)
                {
                    let span = ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    };
                    if let Some(top_run) = run_stack.last_mut().filter(|r| r.rpr_depth > 0) {
                        top_run.vanish_spans.push(span);
                    } else if ppr_rpr_depth > 0 {
                        emit_or_defer(span, &mut run_stack);
                    }
                }
            }
            Event::End(ref e) => {
                let qname = e.name();
                let local = e.local_name();

                if let Some((v_start, v_depth, target_run)) = pending_vanish {
                    if depth == v_depth && is_vanish_tag(local.as_ref()) {
                        let span = ByteSpan {
                            start: v_start,
                            end: ev_end,
                        };
                        if let Some(run_idx) = target_run {
                            if let Some(run) = run_stack.get_mut(run_idx) {
                                run.vanish_spans.push(span);
                            }
                        } else {
                            emit_or_defer(span, &mut run_stack);
                        }
                        pending_vanish = None;
                    }
                }

                if let Some(top_run) = run_stack.last_mut() {
                    if top_run.rpr_depth == depth && qname.as_ref() == "w:rPr" {
                        top_run.rpr_depth = 0;
                    }
                }
                if ppr_rpr_depth == depth && qname.as_ref() == "w:rPr" {
                    ppr_rpr_depth = 0;
                }
                if qname.as_ref() == "w:pPr" && ppr_depth > 0 {
                    ppr_depth -= 1;
                }

                if run_stack.last().is_some_and(|r| r.depth == depth)
                    && qname.as_ref() == "w:r"
                    && let Some(run) = run_stack.pop()
                {
                    if !run.vanish_spans.is_empty()
                        && !run.has_protected_child
                        && fallback_depth == 0
                        && math_depth == 0
                        && pr_change_depth == 0
                    {
                        emit_or_defer(
                            ByteSpan {
                                start: run.start,
                                end: ev_end,
                            },
                            &mut run_stack,
                        );
                    } else {
                        for sp in run.vanish_spans {
                            emit_or_defer(sp, &mut run_stack);
                        }
                        for sp in run.pending_child_patches {
                            emit_or_defer(sp, &mut run_stack);
                        }
                    }
                }

                if qname.as_ref() == "mc:Fallback" && fallback_depth > 0 {
                    fallback_depth -= 1;
                } else if matches!(qname.as_ref(), "m:oMath" | "m:oMathPara") && math_depth > 0 {
                    math_depth -= 1;
                } else if local.as_ref().ends_with("PrChange") && pr_change_depth > 0 {
                    pr_change_depth -= 1;
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        return Ok((xml.to_string(), 0));
    }
    let updated = patches.apply(xml)?;
    wordx_span::verify_well_formed_xml(&updated)?;
    Ok((updated, stripped))
}

fn strip_tags_by_local_name_matching<F>(
    xml: &str,
    local_name: &str,
    pred: F,
) -> Result<(String, usize), ReviewError>
where
    F: Fn(&[(String, String)]) -> bool,
{
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut removed = 0usize;
    let mut pending_start: Option<usize> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Empty(ref e) if e.local_name().as_ref() == local_name => {
                let attrs: Vec<(String, String)> = e
                    .attributes()
                    .flatten()
                    .map(|a| {
                        (
                            a.key.as_ref().to_string(),
                            wordx_span::decode_attr_lossy(&a),
                        )
                    })
                    .collect();
                if pred(&attrs) {
                    patches.delete(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                    removed += 1;
                }
            }
            Event::Start(ref e) if e.local_name().as_ref() == local_name => {
                let attrs: Vec<(String, String)> = e
                    .attributes()
                    .flatten()
                    .map(|a| {
                        (
                            a.key.as_ref().to_string(),
                            wordx_span::decode_attr_lossy(&a),
                        )
                    })
                    .collect();
                if pred(&attrs) {
                    pending_start = Some(ev_start);
                }
            }
            Event::End(ref e) if e.local_name().as_ref() == local_name => {
                if let Some(start) = pending_start.take() {
                    patches.delete(ByteSpan { start, end: ev_end });
                    removed += 1;
                }
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        return Ok((xml.to_string(), 0));
    }
    let updated = patches.apply(xml)?;
    Ok((updated, removed))
}

/// Scans `parts` (`(part_name, xml)`) for duplicate `<wp:docPr id="..."/>` identifiers
/// outside `<mc:Fallback>` blocks.
pub fn find_duplicate_docpr_ids(
    parts: &[(&str, &str)],
) -> Result<Vec<DocPrDuplicate>, ReviewError> {
    let mut occurrences: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for &(part_name, xml) in parts {
        let mut reader = Reader::from_str(xml);
        let mut fallback_depth = 0usize;
        loop {
            match reader
                .read_event()
                .map_err(|e| ReviewError::Xml(e.to_string()))?
            {
                Event::Eof => break,
                Event::Start(ref e) => {
                    if e.name().as_ref() == "mc:Fallback" {
                        fallback_depth += 1;
                        continue;
                    }
                    if fallback_depth == 0 && e.local_name().as_ref() == "docPr" {
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == "id" {
                                let id = wordx_span::decode_attr_lossy(&attr).trim().to_string();
                                if !id.is_empty() {
                                    occurrences
                                        .entry(id)
                                        .or_default()
                                        .push(part_name.to_string());
                                }
                            }
                        }
                    }
                }
                Event::Empty(ref e) => {
                    if fallback_depth == 0 && e.local_name().as_ref() == "docPr" {
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == "id" {
                                let id = wordx_span::decode_attr_lossy(&attr).trim().to_string();
                                if !id.is_empty() {
                                    occurrences
                                        .entry(id)
                                        .or_default()
                                        .push(part_name.to_string());
                                }
                            }
                        }
                    }
                }
                Event::End(ref e) if e.name().as_ref() == "mc:Fallback" => {
                    fallback_depth = fallback_depth.saturating_sub(1);
                }
                _ => {}
            }
        }
    }

    let mut dups = Vec::new();
    for (id, occ_parts) in occurrences {
        if occ_parts.len() > 1 {
            let mut unique_parts = Vec::new();
            for p in &occ_parts {
                if !unique_parts.contains(p) {
                    unique_parts.push(p.clone());
                }
            }
            dups.push(DocPrDuplicate {
                id,
                count: occ_parts.len(),
                parts: unique_parts,
            });
        }
    }
    Ok(dups)
}

/// Evaluates duplicate `<wp:docPr id="..."/>` identifiers from pre-computed
/// [`crate::validate_scan::PartValidationScan`] results.
pub fn find_duplicate_docpr_ids_from_scans(
    parts: &[(&str, &crate::validate_scan::PartValidationScan)],
) -> Result<Vec<DocPrDuplicate>, ReviewError> {
    let mut occurrences: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for &(part_name, scan) in parts {
        if let Some(ref err) = scan.quick_xml_error {
            return Err(ReviewError::Xml(err.clone()));
        }
        for id in &scan.docpr_ids {
            occurrences
                .entry(id.clone())
                .or_default()
                .push(part_name.to_string());
        }
    }

    let mut dups = Vec::new();
    for (id, occ_parts) in occurrences {
        if occ_parts.len() > 1 {
            let mut unique_parts = Vec::new();
            for p in &occ_parts {
                if !unique_parts.contains(p) {
                    unique_parts.push(p.clone());
                }
            }
            dups.push(DocPrDuplicate {
                id,
                count: occ_parts.len(),
                parts: unique_parts,
            });
        }
    }
    Ok(dups)
}

/// Reassigns colliding `<wp:docPr id="..."/>` identifiers sequentially across `parts` via `PatchSet`.
pub fn fix_duplicate_docpr_ids_in_parts(
    parts: &[(&str, &str)],
) -> Result<DocPrFixReport, ReviewError> {
    let duplicates_found = find_duplicate_docpr_ids(parts)?;

    let mut used_ids: BTreeSet<String> = BTreeSet::new();
    let mut max_u32_id = 0u32;
    for &(_, xml) in parts {
        let mut reader = Reader::from_str(xml);
        loop {
            match reader
                .read_event()
                .map_err(|e| ReviewError::Xml(e.to_string()))?
            {
                Event::Eof => break,
                Event::Start(ref e) | Event::Empty(ref e) if e.local_name().as_ref() == "docPr" => {
                    for attr in e.attributes().flatten() {
                        if attr.key.local_name().as_ref() == "id" {
                            let id = wordx_span::decode_attr_lossy(&attr).trim().to_string();
                            if !id.is_empty() {
                                if let Ok(n) = id.parse::<u32>() {
                                    max_u32_id = max_u32_id.max(n);
                                }
                                used_ids.insert(id);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut total_docpr = 0usize;
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();
    let mut next_id = max_u32_id.checked_add(1).unwrap_or(1).max(1);
    let mut updated_parts = Vec::new();
    let mut reassigned_count = 0usize;

    for &(part_name, xml) in parts {
        let mut reader = Reader::from_str(xml);
        reader.config_mut().trim_text(false);
        let mut patches = PatchSet::new();
        let mut fallback_depth = 0usize;

        loop {
            let ev_start = reader.buffer_position() as usize;
            let ev = reader
                .read_event()
                .map_err(|e| ReviewError::Xml(e.to_string()))?;
            let ev_end = reader.buffer_position() as usize;

            let decoded_id = match ev {
                Event::Eof => break,
                Event::Start(ref e) => {
                    if e.name().as_ref() == "mc:Fallback" {
                        fallback_depth += 1;
                        None
                    } else if fallback_depth == 0 && e.local_name().as_ref() == "docPr" {
                        total_docpr += 1;
                        e.attributes()
                            .flatten()
                            .find(|a| a.key.local_name().as_ref() == "id")
                            .map(|a| wordx_span::decode_attr_lossy(&a).trim().to_string())
                    } else {
                        None
                    }
                }
                Event::Empty(ref e) => {
                    if fallback_depth == 0 && e.local_name().as_ref() == "docPr" {
                        total_docpr += 1;
                        e.attributes()
                            .flatten()
                            .find(|a| a.key.local_name().as_ref() == "id")
                            .map(|a| wordx_span::decode_attr_lossy(&a).trim().to_string())
                    } else {
                        None
                    }
                }
                Event::End(ref e) => {
                    if e.name().as_ref() == "mc:Fallback" {
                        fallback_depth = fallback_depth.saturating_sub(1);
                    }
                    None
                }
                _ => None,
            };

            if duplicates_found.is_empty() {
                continue;
            }
            let Some(raw_id) = decoded_id else {
                continue;
            };
            if raw_id.is_empty() || seen_ids.insert(raw_id) {
                continue;
            }

            let tag = &xml[ev_start..ev_end];
            for attr in scan_tag_attributes(tag) {
                if attr.name == "id" || attr.name.ends_with(":id") {
                    let start_id = next_id;
                    while used_ids.contains(&next_id.to_string()) {
                        next_id = next_id.checked_add(1).unwrap_or(1).max(1);
                        if next_id == start_id {
                            return Err(ReviewError::Edit(
                                "exhausted 32-bit wp:docPr id space".to_string(),
                            ));
                        }
                    }
                    let assigned = next_id.to_string();
                    next_id = next_id.checked_add(1).unwrap_or(1).max(1);
                    used_ids.insert(assigned.clone());
                    seen_ids.insert(assigned.clone());
                    patches.replace(
                        ByteSpan {
                            start: ev_start + attr.val_start,
                            end: ev_start + attr.val_end,
                        },
                        assigned,
                    );
                    reassigned_count += 1;
                    break;
                }
            }
        }

        if !patches.is_empty() {
            updated_parts.push((part_name.to_string(), patches.apply(xml)?));
        }
    }

    Ok(DocPrFixReport {
        total_docpr,
        duplicates_found,
        updated_parts,
        reassigned_count,
    })
}

/// Maps an OOXML `.rels` path (e.g. `word/_rels/document.xml.rels`) to its owning part path
/// (`word/document.xml`), or `""` for package-root `_rels/.rels`.
pub fn source_part_for_rels(rels_path: &str) -> Option<String> {
    let norm = rels_path.replace('\\', "/");
    let norm = norm.trim_start_matches('/');
    if norm == "_rels/.rels" {
        return Some(String::new());
    }
    if !norm.ends_with(".rels") {
        return None;
    }
    if let Some(rest) = norm.strip_prefix("_rels/") {
        return rest.strip_suffix(".rels").map(|s| s.to_string());
    }
    let (dir, rels_file) = norm.rsplit_once("/_rels/")?;
    let file = rels_file.strip_suffix(".rels")?;
    if dir.is_empty() {
        Some(file.to_string())
    } else {
        Some(format!("{dir}/{file}"))
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_uri(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn resolve_rel_target_no_frag(owner_part: &str, no_frag: &str) -> String {
    let clean = no_frag.replace('\\', "/");
    let mut segs: Vec<&str> = Vec::new();
    if !clean.starts_with('/') && !owner_part.is_empty() {
        if let Some((dir, _)) = owner_part.rsplit_once('/') {
            for s in dir.split('/') {
                if !s.is_empty() {
                    segs.push(s);
                }
            }
        }
    }
    for s in clean.trim_start_matches('/').split('/') {
        match s {
            "" | "." => {}
            ".." => {
                segs.pop();
            }
            part => segs.push(part),
        }
    }
    segs.join("/")
}

fn resolve_rel_target_raw(owner_part: &str, target: &str) -> String {
    let no_frag = target.split('#').next().unwrap_or(target);
    resolve_rel_target_no_frag(owner_part, no_frag)
}

/// Resolves a relationship `Target` relative to `owner_part` into a normalized archive path.
pub fn resolve_rel_target(owner_part: &str, target: &str) -> String {
    let no_frag = target.split('#').next().unwrap_or(target);
    let decoded = percent_decode_uri(no_frag);
    resolve_rel_target_no_frag(owner_part, &decoded)
}

/// Collects all relationship IDs (`r:id`, `r:embed`, `r:link`, `r:*`, `o:relid`) referenced in an XML part.
pub fn collect_part_rel_ids(xml: &str) -> Result<BTreeSet<String>, ReviewError> {
    let mut ids = BTreeSet::new();
    let mut reader = Reader::from_str(xml);
    loop {
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?
        {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                for attr in e.attributes().flatten() {
                    let key = attr.key.as_ref();
                    if key.starts_with("r:") || key == "o:relid" {
                        let decoded = wordx_span::decode_attr_lossy(&attr);
                        let trimmed = decoded.trim();
                        if !trimmed.is_empty() {
                            ids.insert(trimmed.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(ids)
}

/// Audits `word/media/*` parts against XML relationship references and `.rels` declarations.
pub fn audit_media_references(
    media_parts: &[(String, u64)],
    xml_parts: &[(&str, &str)],
    rels_parts: &[(&str, &str)],
) -> Result<MediaAuditReport, ReviewError> {
    if media_parts.is_empty() {
        return Ok(MediaAuditReport {
            referenced_media_parts: Vec::new(),
            unused_media_parts: Vec::new(),
            unused_media_bytes: 0,
            orphaned_media_rels: Vec::new(),
        });
    }

    let mut rids_by_part: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for &(part_name, xml) in xml_parts {
        let norm = part_name
            .replace('\\', "/")
            .trim_start_matches('/')
            .to_string();
        let ids = collect_part_rel_ids(xml)?;
        rids_by_part.insert(norm, ids);
    }

    audit_media_references_with_rids(media_parts, &rids_by_part, rels_parts)
}

/// Audits `word/media/*` parts using relationship IDs pre-collected by
/// [`crate::validate_scan::PartValidationScan`], short-circuiting immediately when
/// `media_parts` is empty.
pub fn audit_media_references_from_scans(
    media_parts: &[(String, u64)],
    scanned_xml_parts: &[(&str, &crate::validate_scan::PartValidationScan)],
    rels_parts: &[(&str, &str)],
) -> Result<MediaAuditReport, ReviewError> {
    if media_parts.is_empty() {
        return Ok(MediaAuditReport {
            referenced_media_parts: Vec::new(),
            unused_media_parts: Vec::new(),
            unused_media_bytes: 0,
            orphaned_media_rels: Vec::new(),
        });
    }

    let mut rids_by_part: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for &(part_name, scan) in scanned_xml_parts {
        if let Some(ref err) = scan.quick_xml_error {
            return Err(ReviewError::Xml(err.clone()));
        }
        let norm = part_name
            .replace('\\', "/")
            .trim_start_matches('/')
            .to_string();
        rids_by_part.insert(norm, scan.all_rel_ids.clone());
    }

    audit_media_references_with_rids(media_parts, &rids_by_part, rels_parts)
}

fn audit_media_references_with_rids(
    media_parts: &[(String, u64)],
    rids_by_part: &BTreeMap<String, BTreeSet<String>>,
    rels_parts: &[(&str, &str)],
) -> Result<MediaAuditReport, ReviewError> {
    let mut media_sizes: BTreeMap<String, u64> = BTreeMap::new();
    for (name, size) in media_parts {
        let norm = name.replace('\\', "/").trim_start_matches('/').to_string();
        media_sizes.insert(norm, *size);
    }

    let mut referenced_media: BTreeSet<String> = BTreeSet::new();
    let mut orphaned_media_rels: Vec<(String, String, String)> = Vec::new();

    for &(rels_path, rels_xml) in rels_parts {
        let Some(owner_part) = source_part_for_rels(rels_path) else {
            continue;
        };
        let live_rids = rids_by_part.get(&owner_part);
        let mut reader = Reader::from_str(rels_xml);
        loop {
            match reader
                .read_event()
                .map_err(|e| ReviewError::Xml(e.to_string()))?
            {
                Event::Eof => break,
                Event::Start(ref e) | Event::Empty(ref e)
                    if e.local_name().as_ref() == "Relationship" =>
                {
                    let mut id = None;
                    let mut target = None;
                    let mut is_external = false;
                    for attr in e.attributes().flatten() {
                        match attr.key.as_ref() {
                            "Id" => {
                                id = Some(wordx_span::decode_attr_lossy(&attr).trim().to_string());
                            }
                            "Target" => {
                                target =
                                    Some(wordx_span::decode_attr_lossy(&attr).trim().to_string());
                            }
                            "TargetMode" => {
                                is_external = wordx_span::decode_attr_lossy(&attr)
                                    .trim()
                                    .eq_ignore_ascii_case("External");
                            }
                            _ => {}
                        }
                    }
                    if is_external {
                        continue;
                    }
                    let (Some(id), Some(target)) = (id, target) else {
                        continue;
                    };
                    let resolved_decoded = resolve_rel_target(&owner_part, &target);
                    let resolved_raw = resolve_rel_target_raw(&owner_part, &target);
                    if resolved_decoded.starts_with("word/media/")
                        || resolved_raw.starts_with("word/media/")
                    {
                        if live_rids.is_some_and(|set| set.contains(&id)) {
                            if media_sizes.contains_key(&resolved_decoded) {
                                referenced_media.insert(resolved_decoded);
                            } else if media_sizes.contains_key(&resolved_raw) {
                                referenced_media.insert(resolved_raw);
                            }
                        } else {
                            let resolved = if media_sizes.contains_key(&resolved_raw)
                                && !media_sizes.contains_key(&resolved_decoded)
                            {
                                resolved_raw
                            } else {
                                resolved_decoded
                            };
                            orphaned_media_rels.push((rels_path.to_string(), id, resolved));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut unused_media_parts = Vec::new();
    let mut unused_media_bytes = 0u64;
    for (media_path, size) in &media_sizes {
        if !referenced_media.contains(media_path) {
            unused_media_parts.push(media_path.clone());
            unused_media_bytes = unused_media_bytes.saturating_add(*size);
        }
    }

    Ok(MediaAuditReport {
        referenced_media_parts: referenced_media.into_iter().collect(),
        unused_media_parts,
        unused_media_bytes,
        orphaned_media_rels,
    })
}

/// Removes orphaned `<Relationship Id="..."/>` entries listed in `orphaned_rel_ids` from a `.rels` part via `PatchSet`.
pub fn prune_unused_media_rels_in_xml(
    rels_xml: &str,
    orphaned_rel_ids: &BTreeSet<String>,
) -> Result<(String, usize), ReviewError> {
    if orphaned_rel_ids.is_empty() {
        return Ok((rels_xml.to_string(), 0));
    }
    strip_tags_by_local_name_matching(rels_xml, "Relationship", |attrs| {
        attrs
            .iter()
            .any(|(k, v)| k == "Id" && orphaned_rel_ids.contains(v.trim()))
    })
}

/// Removes `<Override PartName="..."/>` entries in `[Content_Types].xml` matching `removed_parts` via `PatchSet`.
pub fn prune_content_type_overrides_for_parts(
    ct_xml: &str,
    removed_parts: &BTreeSet<String>,
) -> Result<(String, usize), ReviewError> {
    if removed_parts.is_empty() {
        return Ok((ct_xml.to_string(), 0));
    }
    strip_tags_by_local_name_matching(ct_xml, "Override", |attrs| {
        attrs.iter().any(|(k, v)| {
            k == "PartName" && removed_parts.contains(v.trim().trim_start_matches('/'))
        })
    })
}

fn normalize_archive_path(raw: &str) -> String {
    raw.replace('\\', "/").trim_start_matches('/').to_string()
}

const ALLOWED_EXTERNAL_URI_SCHEMES: &[&str] = &["https", "http", "mailto", "ftp"];

fn extract_uri_scheme(cleaned: &str) -> Option<&str> {
    let colon = cleaned.find(':')?;
    let scheme = cleaned.get(..colon)?;
    let mut bytes = scheme.bytes();
    let first = bytes.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) {
        Some(scheme)
    } else {
        None
    }
}

fn classify_non_allowlisted_scheme(scheme: &str) -> &'static str {
    match scheme {
        "javascript" => "javascript:",
        "vbscript" => "vbscript:",
        "data" => "data:",
        "file" => "file:",
        "smb" => "smb:",
        "search-ms" => "search-ms:",
        "ms-msdt" => "ms-msdt:",
        "mhtml" => "mhtml:",
        "ms-word" => "ms-word:",
        "shell" => "shell:",
        _ => "non-allowlisted URI scheme",
    }
}

fn normalize_uri_for_classification(trimmed: &str) -> String {
    trimmed
        .chars()
        .filter(|c| !c.is_control() && !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn starts_with_unc_or_network_prefix(s: &str) -> bool {
    s.starts_with("\\\\") || s.starts_with("//") || s.starts_with("/\\") || s.starts_with("\\/")
}

/// Classifies dangerous relationship target URIs against an explicit safe-scheme allowlist
/// (`https:`, `http:`, `mailto:`, `ftp:`), rejecting control characters and UNC / scheme-relative
/// network paths (`\\`, `//`, `/\`, `\/`).
///
/// When `is_external` is `true` (`TargetMode="External"`), targets with an explicit URI scheme
/// MUST use an allowlisted scheme after stripping control/whitespace characters and lowercasing,
/// while valid schemeless relative `.docx` link targets (e.g. `../relative/path.html`,
/// `appendix.pdf`) and `#bookmark` fragments are allowed.
///
/// When `is_external` is `false` (internal OOXML archive relationship), relative archive paths
/// (e.g. `styles.xml`, `../media/image1.png`) and `#bookmark` fragment anchors without a URI
/// scheme are allowed, while UNC/network prefixes, control characters, and any URI scheme prefix
/// are flagged.
pub fn classify_dangerous_rel_uri_for_mode(
    target: &str,
    is_external: bool,
) -> Option<&'static str> {
    let trimmed = target.trim();
    let cleaned = normalize_uri_for_classification(trimmed);
    if starts_with_unc_or_network_prefix(trimmed) || starts_with_unc_or_network_prefix(&cleaned) {
        return Some("UNC network share");
    }

    if let Some(scheme) = extract_uri_scheme(&cleaned) {
        if is_external {
            if !ALLOWED_EXTERNAL_URI_SCHEMES.contains(&scheme) {
                return Some(classify_non_allowlisted_scheme(scheme));
            }
        } else if ALLOWED_EXTERNAL_URI_SCHEMES.contains(&scheme) {
            return Some("unexpected URI scheme in internal relationship");
        } else {
            return Some(classify_non_allowlisted_scheme(scheme));
        }
    }

    if target.chars().any(char::is_control) {
        return Some("control character in URI");
    }

    None
}

/// Classifies dangerous relationship target URI schemes outside the safe allowlist
/// (`https:`, `http:`, `mailto:`, `ftp:`), control characters, or UNC / scheme-relative network
/// paths (`\\server\share`, `//server/share`).
///
/// Valid schemeless relative `.docx` link targets (e.g. `../relative/path.html`, `appendix.pdf`)
/// and `#bookmark` fragments without control characters or network prefixes are allowed.
///
/// For relationship-mode-aware checks (which also reject URI schemes on internal relationships),
/// prefer [`classify_dangerous_rel_uri_for_mode`].
pub fn classify_dangerous_rel_uri(target: &str) -> Option<&'static str> {
    classify_dangerous_rel_uri_for_mode(target, true)
}

/// Returns `true` when `part_name` corresponds to an embedded binary OLE object
/// (`embeddings/*.bin`, e.g. `word/embeddings/oleObject1.bin`).
pub fn is_ole_embedding_part(part_name: &str) -> bool {
    let norm = normalize_archive_path(part_name).to_ascii_lowercase();
    let base = norm.rsplit('/').next().unwrap_or(&norm);
    (norm.starts_with("embeddings/") || norm.contains("/embeddings/")) && base.ends_with(".bin")
}

/// Returns `true` when `part_name` corresponds to a VBA macro, ActiveX control, or attached toolbar.
pub fn is_macro_or_activex_part(part_name: &str) -> bool {
    let norm = normalize_archive_path(part_name).to_ascii_lowercase();
    if norm.ends_with('/') {
        return false;
    }
    let base = norm.rsplit('/').next().unwrap_or(&norm);
    base == "vbaproject.bin"
        || base == "vbadata.xml"
        || norm.starts_with("activex/")
        || norm.contains("/activex/")
        || base.starts_with("attachedtoolbars")
}

fn is_ole_object_rel_type(rel_type: &str) -> bool {
    rel_type.trim().to_ascii_lowercase().ends_with("/oleobject")
}

fn is_attached_template_rel_type(rel_type: &str) -> bool {
    rel_type
        .trim()
        .to_ascii_lowercase()
        .ends_with("/attachedtemplate")
}

fn is_image_rel_type(rel_type: &str) -> bool {
    rel_type.trim().to_ascii_lowercase().ends_with("/image")
}

fn is_hyperlink_rel_type(rel_type: &str) -> bool {
    rel_type.trim().to_ascii_lowercase().ends_with("/hyperlink")
}

fn is_macro_rel_type(rel_type: &str) -> bool {
    let lower = rel_type.trim().to_ascii_lowercase();
    lower.ends_with("/vbaproject")
        || lower.ends_with("/attachedtoolbars")
        || lower.ends_with("/activex")
        || lower.ends_with("/control")
}

struct ParsedRel<'a> {
    id: &'a str,
    rel_type: &'a str,
    target: &'a str,
    is_external: bool,
}

fn extract_rel_attrs(e: &quick_xml::events::BytesStart<'_>) -> (String, String, String, bool) {
    let mut id = String::new();
    let mut rel_type = String::new();
    let mut target = String::new();
    let mut is_external = false;
    for attr in e.attributes().flatten() {
        match attr.key.as_ref() {
            "Id" => id = wordx_span::decode_attr_lossy(&attr).trim().to_string(),
            "Type" => rel_type = wordx_span::decode_attr_lossy(&attr).trim().to_string(),
            "Target" => target = wordx_span::decode_attr_lossy(&attr).trim().to_string(),
            "TargetMode" => {
                is_external = wordx_span::decode_attr_lossy(&attr)
                    .trim()
                    .eq_ignore_ascii_case("External");
            }
            _ => {}
        }
    }
    (id, rel_type, target, is_external)
}

/// Audits package parts, `[Content_Types].xml`, `word/settings.xml`, `*.rels`, and XML parts for
/// active security threats (non-allowlisted URI schemes, UNC/scheme-relative paths, or unexpected
/// schemes in internal relationships, `<w:attachedTemplate>`, external tracking-pixel image links,
/// and VBA/ActiveX macro parts), while separately reporting benign embedded OLE objects
/// (`embeddings/*.bin`) without marking the package unclean.
pub fn audit_package_security(
    part_names: &[String],
    xml_parts: &[(&str, &str)],
    rels_parts: &[(&str, &str)],
) -> Result<SecurityAuditReport, ReviewError> {
    let mut findings: Vec<SecurityFinding> = Vec::new();

    for name in part_names {
        let norm = normalize_archive_path(name);
        if is_macro_or_activex_part(&norm) {
            findings.push(SecurityFinding {
                kind: SecurityThreatKind::MacroOrActiveX,
                part: norm.clone(),
                rel_id: None,
                target: None,
                detail: format!("macro/ActiveX binary part '{norm}' present in package"),
            });
        } else if is_ole_embedding_part(&norm) {
            findings.push(SecurityFinding {
                kind: SecurityThreatKind::OleEmbedding,
                part: norm.clone(),
                rel_id: None,
                target: None,
                detail: format!("embedded OLE object part '{norm}' present in package"),
            });
        }
    }

    // Map (rels_path, id) -> (rel_type, target, is_external)
    let mut external_rel_by_owner: BTreeMap<String, BTreeMap<String, (String, String)>> =
        BTreeMap::new();
    let mut settings_rels: BTreeMap<String, String> = BTreeMap::new();
    let mut flagged_tracking_rels: BTreeSet<(String, String)> = BTreeSet::new();

    for &(rels_path, rels_xml) in rels_parts {
        let owner_part = source_part_for_rels(rels_path).unwrap_or_default();
        let mut reader = Reader::from_str(rels_xml);
        loop {
            match reader
                .read_event()
                .map_err(|e| ReviewError::Xml(e.to_string()))?
            {
                Event::Eof => break,
                Event::Start(ref e) | Event::Empty(ref e)
                    if e.local_name().as_ref() == "Relationship" =>
                {
                    let (id, rel_type, target, is_external) = extract_rel_attrs(e);
                    let rel = ParsedRel {
                        id: &id,
                        rel_type: &rel_type,
                        target: &target,
                        is_external,
                    };

                    if rels_path == "word/_rels/settings.xml.rels"
                        && is_attached_template_rel_type(rel.rel_type)
                    {
                        settings_rels.insert(rel.id.to_string(), rel.target.to_string());
                    }

                    if let Some(scheme) =
                        classify_dangerous_rel_uri_for_mode(rel.target, rel.is_external)
                    {
                        findings.push(SecurityFinding {
                            kind: SecurityThreatKind::DangerousRelUri,
                            part: rels_path.to_string(),
                            rel_id: (!rel.id.is_empty()).then(|| rel.id.to_string()),
                            target: Some(rel.target.to_string()),
                            detail: format!(
                                "dangerous URI scheme/path ({scheme}) in relationship '{}'",
                                rel.id
                            ),
                        });
                    }

                    if is_attached_template_rel_type(rel.rel_type)
                        && rels_path != "word/_rels/settings.xml.rels"
                    {
                        findings.push(SecurityFinding {
                            kind: SecurityThreatKind::ExternalTemplate,
                            part: rels_path.to_string(),
                            rel_id: (!rel.id.is_empty()).then(|| rel.id.to_string()),
                            target: Some(rel.target.to_string()),
                            detail: format!("attachedTemplate relationship '{}'", rel.id),
                        });
                    }

                    let resolved_target =
                        (!rel.is_external).then(|| resolve_rel_target(&owner_part, rel.target));
                    let points_to_macro = resolved_target
                        .as_deref()
                        .is_some_and(is_macro_or_activex_part);
                    if is_macro_rel_type(rel.rel_type) || points_to_macro {
                        findings.push(SecurityFinding {
                            kind: SecurityThreatKind::MacroOrActiveX,
                            part: rels_path.to_string(),
                            rel_id: (!rel.id.is_empty()).then(|| rel.id.to_string()),
                            target: Some(rel.target.to_string()),
                            detail: format!("macro/ActiveX relationship '{}'", rel.id),
                        });
                    } else if is_ole_object_rel_type(rel.rel_type)
                        && resolved_target
                            .as_deref()
                            .is_some_and(is_ole_embedding_part)
                    {
                        findings.push(SecurityFinding {
                            kind: SecurityThreatKind::OleEmbedding,
                            part: rels_path.to_string(),
                            rel_id: (!rel.id.is_empty()).then(|| rel.id.to_string()),
                            target: Some(rel.target.to_string()),
                            detail: format!("embedded OLE object relationship '{}'", rel.id),
                        });
                    }

                    if rel.is_external {
                        external_rel_by_owner
                            .entry(owner_part.clone())
                            .or_default()
                            .insert(
                                rel.id.to_string(),
                                (rel.rel_type.to_string(), rel.target.to_string()),
                            );
                        if is_image_rel_type(rel.rel_type) {
                            flagged_tracking_rels.insert((owner_part.clone(), rel.id.to_string()));
                            findings.push(SecurityFinding {
                                kind: SecurityThreatKind::ExternalTrackingLink,
                                part: rels_path.to_string(),
                                rel_id: (!rel.id.is_empty()).then(|| rel.id.to_string()),
                                target: Some(rel.target.to_string()),
                                detail: format!(
                                    "external image relationship '{}' (potential tracking pixel)",
                                    rel.id
                                ),
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut saw_settings_template_rids: BTreeSet<String> = BTreeSet::new();
    for &(part_name, xml) in xml_parts {
        let norm = normalize_archive_path(part_name);
        let mut reader = Reader::from_str(xml);
        loop {
            match reader
                .read_event()
                .map_err(|e| ReviewError::Xml(e.to_string()))?
            {
                Event::Eof => break,
                Event::Start(ref e) | Event::Empty(ref e) => {
                    let lname = e.local_name();
                    if norm == "[Content_Types].xml" {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "ContentType" {
                                let ct = wordx_span::decode_attr_lossy(&attr);
                                let lower = ct.to_ascii_lowercase();
                                if lower.contains("vbaproject")
                                    || lower.contains("activex")
                                    || lower.contains("macroenabled")
                                {
                                    findings.push(SecurityFinding {
                                        kind: SecurityThreatKind::MacroOrActiveX,
                                        part: norm.clone(),
                                        rel_id: None,
                                        target: Some(ct),
                                        detail: "macro-enabled or ActiveX ContentType declared"
                                            .to_string(),
                                    });
                                }
                            }
                        }
                    } else if norm == "word/settings.xml" && lname.as_ref() == "attachedTemplate" {
                        let r_id = e.attributes().flatten().find_map(|a| {
                            (a.key.as_ref() == "r:id")
                                .then(|| wordx_span::decode_attr_lossy(&a).trim().to_string())
                        });
                        if let Some(ref id) = r_id {
                            saw_settings_template_rids.insert(id.clone());
                        }
                        let target = r_id.as_ref().and_then(|id| settings_rels.get(id).cloned());
                        findings.push(SecurityFinding {
                            kind: SecurityThreatKind::ExternalTemplate,
                            part: norm.clone(),
                            rel_id: r_id,
                            target,
                            detail: "<w:attachedTemplate> declared in word/settings.xml"
                                .to_string(),
                        });
                    } else if matches!(lname.as_ref(), "blip" | "imagedata") {
                        let ext_rels = external_rel_by_owner.get(&norm);
                        for attr in e.attributes().flatten() {
                            let key = attr.key.as_ref();
                            let is_rlink = key == "r:link";
                            if !is_rlink && !matches!(key, "r:embed" | "r:id" | "o:relid") {
                                continue;
                            }
                            let decoded = wordx_span::decode_attr_lossy(&attr);
                            let val = decoded.trim();
                            if val.is_empty() {
                                continue;
                            }
                            let is_ext_img = ext_rels.is_some_and(|m| m.contains_key(val));
                            if (is_rlink || is_ext_img)
                                && !flagged_tracking_rels
                                    .iter()
                                    .any(|(p, r)| p == &norm && r == val)
                            {
                                let val_owned = val.to_string();
                                flagged_tracking_rels.insert((norm.clone(), val_owned.clone()));
                                let target = ext_rels
                                    .and_then(|m| m.get(val_owned.as_str()))
                                    .map(|(_, tgt)| tgt.clone());
                                findings.push(SecurityFinding {
                                    kind: SecurityThreatKind::ExternalTrackingLink,
                                    part: norm.clone(),
                                    rel_id: Some(val_owned),
                                    target,
                                    detail: format!(
                                        "external image/tracking-pixel attribute '{key}' in <{}>",
                                        e.name().as_ref()
                                    ),
                                });
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    for (rid, tgt) in &settings_rels {
        if !saw_settings_template_rids.contains(rid) {
            findings.push(SecurityFinding {
                kind: SecurityThreatKind::ExternalTemplate,
                part: "word/_rels/settings.xml.rels".to_string(),
                rel_id: Some(rid.clone()),
                target: Some(tgt.clone()),
                detail: format!("attachedTemplate relationship '{rid}'"),
            });
        }
    }

    let mut dangerous_rel_uris = 0usize;
    let mut external_templates = 0usize;
    let mut external_tracking_links = 0usize;
    let mut macro_or_activex_parts = 0usize;
    let mut ole_embeddings = 0usize;
    for f in &findings {
        match f.kind {
            SecurityThreatKind::DangerousRelUri => dangerous_rel_uris += 1,
            SecurityThreatKind::ExternalTemplate => external_templates += 1,
            SecurityThreatKind::ExternalTrackingLink => external_tracking_links += 1,
            SecurityThreatKind::MacroOrActiveX => macro_or_activex_parts += 1,
            SecurityThreatKind::OleEmbedding => ole_embeddings += 1,
        }
    }

    let is_clean = dangerous_rel_uris == 0
        && external_templates == 0
        && external_tracking_links == 0
        && macro_or_activex_parts == 0;

    Ok(SecurityAuditReport {
        is_clean,
        dangerous_rel_uris,
        external_templates,
        external_tracking_links,
        macro_or_activex_parts,
        ole_embeddings,
        findings,
    })
}

/// Audits package parts, `.rels` declarations, and pre-computed
/// [`crate::validate_scan::PartValidationScan`] results for security hazards without re-parsing
/// XML parts.
pub fn audit_package_security_from_scans(
    part_names: &[String],
    scanned_xml_parts: &[(&str, &crate::validate_scan::PartValidationScan)],
    rels_parts: &[(&str, &str)],
) -> Result<SecurityAuditReport, ReviewError> {
    let mut findings = Vec::new();

    for name in part_names {
        let norm = normalize_archive_path(name);
        if is_macro_or_activex_part(&norm) {
            findings.push(SecurityFinding {
                kind: SecurityThreatKind::MacroOrActiveX,
                part: norm.clone(),
                rel_id: None,
                target: None,
                detail: format!("macro/ActiveX binary part '{norm}' present in package"),
            });
        } else if is_ole_embedding_part(&norm) {
            findings.push(SecurityFinding {
                kind: SecurityThreatKind::OleEmbedding,
                part: norm.clone(),
                rel_id: None,
                target: None,
                detail: format!("embedded OLE object part '{norm}' present in package"),
            });
        }
    }

    let mut external_rel_by_owner: BTreeMap<String, BTreeMap<String, (String, String)>> =
        BTreeMap::new();
    let mut settings_rels: BTreeMap<String, String> = BTreeMap::new();
    let mut flagged_tracking_rels: BTreeSet<(String, String)> = BTreeSet::new();

    for &(rels_path, rels_xml) in rels_parts {
        let owner_part = source_part_for_rels(rels_path).unwrap_or_default();
        let mut reader = Reader::from_str(rels_xml);
        loop {
            match reader
                .read_event()
                .map_err(|e| ReviewError::Xml(e.to_string()))?
            {
                Event::Eof => break,
                Event::Start(ref e) | Event::Empty(ref e)
                    if e.local_name().as_ref() == "Relationship" =>
                {
                    let (id, rel_type, target, is_external) = extract_rel_attrs(e);
                    let rel = ParsedRel {
                        id: &id,
                        rel_type: &rel_type,
                        target: &target,
                        is_external,
                    };

                    if rels_path == "word/_rels/settings.xml.rels"
                        && is_attached_template_rel_type(rel.rel_type)
                    {
                        settings_rels.insert(rel.id.to_string(), rel.target.to_string());
                    }

                    if let Some(scheme) =
                        classify_dangerous_rel_uri_for_mode(rel.target, rel.is_external)
                    {
                        findings.push(SecurityFinding {
                            kind: SecurityThreatKind::DangerousRelUri,
                            part: rels_path.to_string(),
                            rel_id: (!rel.id.is_empty()).then(|| rel.id.to_string()),
                            target: Some(rel.target.to_string()),
                            detail: format!(
                                "dangerous URI scheme/path ({scheme}) in relationship '{}'",
                                rel.id
                            ),
                        });
                    }

                    if is_attached_template_rel_type(rel.rel_type)
                        && rels_path != "word/_rels/settings.xml.rels"
                    {
                        findings.push(SecurityFinding {
                            kind: SecurityThreatKind::ExternalTemplate,
                            part: rels_path.to_string(),
                            rel_id: (!rel.id.is_empty()).then(|| rel.id.to_string()),
                            target: Some(rel.target.to_string()),
                            detail: format!("attachedTemplate relationship '{}'", rel.id),
                        });
                    }

                    let resolved_target =
                        (!rel.is_external).then(|| resolve_rel_target(&owner_part, rel.target));
                    let points_to_macro = resolved_target
                        .as_deref()
                        .is_some_and(is_macro_or_activex_part);
                    if is_macro_rel_type(rel.rel_type) || points_to_macro {
                        findings.push(SecurityFinding {
                            kind: SecurityThreatKind::MacroOrActiveX,
                            part: rels_path.to_string(),
                            rel_id: (!rel.id.is_empty()).then(|| rel.id.to_string()),
                            target: Some(rel.target.to_string()),
                            detail: format!("macro/ActiveX relationship '{}'", rel.id),
                        });
                    } else if is_ole_object_rel_type(rel.rel_type)
                        && resolved_target
                            .as_deref()
                            .is_some_and(is_ole_embedding_part)
                    {
                        findings.push(SecurityFinding {
                            kind: SecurityThreatKind::OleEmbedding,
                            part: rels_path.to_string(),
                            rel_id: (!rel.id.is_empty()).then(|| rel.id.to_string()),
                            target: Some(rel.target.to_string()),
                            detail: format!("embedded OLE object relationship '{}'", rel.id),
                        });
                    }

                    if rel.is_external {
                        external_rel_by_owner
                            .entry(owner_part.clone())
                            .or_default()
                            .insert(
                                rel.id.to_string(),
                                (rel.rel_type.to_string(), rel.target.to_string()),
                            );
                        if is_image_rel_type(rel.rel_type) {
                            flagged_tracking_rels.insert((owner_part.clone(), rel.id.to_string()));
                            findings.push(SecurityFinding {
                                kind: SecurityThreatKind::ExternalTrackingLink,
                                part: rels_path.to_string(),
                                rel_id: (!rel.id.is_empty()).then(|| rel.id.to_string()),
                                target: Some(rel.target.to_string()),
                                detail: format!(
                                    "external image relationship '{}' (potential tracking pixel)",
                                    rel.id
                                ),
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut saw_settings_template_rids: BTreeSet<String> = BTreeSet::new();
    for &(part_name, scan) in scanned_xml_parts {
        if let Some(ref err) = scan.quick_xml_error {
            return Err(ReviewError::Xml(err.clone()));
        }
        let norm = normalize_archive_path(part_name);
        if norm == "[Content_Types].xml" {
            for ct in &scan.macro_content_types {
                findings.push(SecurityFinding {
                    kind: SecurityThreatKind::MacroOrActiveX,
                    part: norm.clone(),
                    rel_id: None,
                    target: Some(ct.clone()),
                    detail: "macro-enabled or ActiveX ContentType declared".to_string(),
                });
            }
        } else if norm == "word/settings.xml" {
            for r_id in &scan.attached_template_rids {
                if let Some(id) = r_id {
                    saw_settings_template_rids.insert(id.clone());
                }
                let target = r_id.as_ref().and_then(|id| settings_rels.get(id).cloned());
                findings.push(SecurityFinding {
                    kind: SecurityThreatKind::ExternalTemplate,
                    part: norm.clone(),
                    rel_id: r_id.clone(),
                    target,
                    detail: "<w:attachedTemplate> declared in word/settings.xml".to_string(),
                });
            }
        } else if !scan.image_rel_refs.is_empty() {
            let ext_rels = external_rel_by_owner.get(&norm);
            for img_ref in &scan.image_rel_refs {
                let is_rlink = img_ref.attr_key == "r:link";
                let is_ext_img = ext_rels.is_some_and(|m| m.contains_key(&img_ref.rel_id));
                if (is_rlink || is_ext_img)
                    && !flagged_tracking_rels
                        .iter()
                        .any(|(p, r)| p == &norm && r == &img_ref.rel_id)
                {
                    flagged_tracking_rels.insert((norm.clone(), img_ref.rel_id.clone()));
                    let target = ext_rels
                        .and_then(|m| m.get(img_ref.rel_id.as_str()))
                        .map(|(_, tgt)| tgt.clone());
                    findings.push(SecurityFinding {
                        kind: SecurityThreatKind::ExternalTrackingLink,
                        part: norm.clone(),
                        rel_id: Some(img_ref.rel_id.clone()),
                        target,
                        detail: format!(
                            "external image/tracking-pixel attribute '{}' in <{}>",
                            img_ref.attr_key, img_ref.elem_qname
                        ),
                    });
                }
            }
        }
    }

    for (rid, tgt) in &settings_rels {
        if !saw_settings_template_rids.contains(rid) {
            findings.push(SecurityFinding {
                kind: SecurityThreatKind::ExternalTemplate,
                part: "word/_rels/settings.xml.rels".to_string(),
                rel_id: Some(rid.clone()),
                target: Some(tgt.clone()),
                detail: format!("attachedTemplate relationship '{rid}'"),
            });
        }
    }

    let mut dangerous_rel_uris = 0usize;
    let mut external_templates = 0usize;
    let mut external_tracking_links = 0usize;
    let mut macro_or_activex_parts = 0usize;
    let mut ole_embeddings = 0usize;
    for f in &findings {
        match f.kind {
            SecurityThreatKind::DangerousRelUri => dangerous_rel_uris += 1,
            SecurityThreatKind::ExternalTemplate => external_templates += 1,
            SecurityThreatKind::ExternalTrackingLink => external_tracking_links += 1,
            SecurityThreatKind::MacroOrActiveX => macro_or_activex_parts += 1,
            SecurityThreatKind::OleEmbedding => ole_embeddings += 1,
        }
    }

    let is_clean = dangerous_rel_uris == 0
        && external_templates == 0
        && external_tracking_links == 0
        && macro_or_activex_parts == 0;

    Ok(SecurityAuditReport {
        is_clean,
        dangerous_rel_uris,
        external_templates,
        external_tracking_links,
        macro_or_activex_parts,
        ole_embeddings,
        findings,
    })
}

/// Strips `<w:attachedTemplate>` elements from `word/settings.xml` via `PatchSet`.
pub fn strip_external_template_in_settings(
    settings_xml: &str,
) -> Result<(String, usize), ReviewError> {
    strip_tags_by_local_name_matching(settings_xml, "attachedTemplate", |_| true)
}

/// Strips matching security-sensitive `<Relationship>` tags from a `.rels` part via `PatchSet`,
/// returning removed IDs grouped by target kind so referencing XML parts can also be cleaned cleanly.
pub fn strip_security_rels_in_xml(
    rels_xml: &str,
    owner_part: &str,
    strip_macros: bool,
    strip_external_templates: bool,
    strip_tracking_links: bool,
) -> Result<SecurityRelStripResult, ReviewError> {
    let mut reader = Reader::from_str(rels_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut out = SecurityRelStripResult::default();
    let mut pending_start: Option<(usize, u8, String)> = None;

    // Kind tag constants: 1=template, 2=tracking, 3=dangerous, 4=macro
    let classify_rel = |id: &str, rel_type: &str, target: &str, is_external: bool| -> Option<u8> {
        if strip_external_templates && is_attached_template_rel_type(rel_type) {
            return Some(1);
        }
        let points_to_macro =
            !is_external && is_macro_or_activex_part(&resolve_rel_target(owner_part, target));
        if strip_macros && (is_macro_rel_type(rel_type) || points_to_macro) {
            return Some(4);
        }
        if strip_tracking_links && is_external && is_image_rel_type(rel_type) {
            return Some(2);
        }
        if strip_tracking_links
            && classify_dangerous_rel_uri_for_mode(target, is_external).is_some()
        {
            return Some(3);
        }
        let _ = id;
        None
    };

    let mut record_removal = |kind: u8, id: String, rel_type: &str| match kind {
        1 => out.removed_template_rels += 1,
        2 => {
            out.removed_tracking_rels += 1;
            if !id.is_empty() {
                out.removed_tracking_rids.insert(id);
            }
        }
        3 => {
            out.removed_dangerous_rels += 1;
            if !id.is_empty() {
                if is_image_rel_type(rel_type) {
                    out.removed_tracking_rids.insert(id);
                } else if is_hyperlink_rel_type(rel_type) {
                    out.removed_hyperlink_rids.insert(id);
                }
            }
        }
        4 => {
            out.removed_macro_rels += 1;
            if !id.is_empty() {
                out.removed_control_rids.insert(id);
            }
        }
        _ => {}
    };

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Empty(ref e) if e.local_name().as_ref() == "Relationship" => {
                let (id, rel_type, target, is_external) = extract_rel_attrs(e);
                if let Some(kind) = classify_rel(&id, &rel_type, &target, is_external) {
                    patches.delete(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                    record_removal(kind, id, &rel_type);
                }
            }
            Event::Start(ref e) if e.local_name().as_ref() == "Relationship" => {
                let (id, rel_type, target, is_external) = extract_rel_attrs(e);
                if let Some(kind) = classify_rel(&id, &rel_type, &target, is_external) {
                    pending_start = Some((ev_start, kind, format!("{id}\0{rel_type}")));
                }
            }
            Event::End(ref e) if e.local_name().as_ref() == "Relationship" => {
                if let Some((start, kind, meta)) = pending_start.take() {
                    patches.delete(ByteSpan { start, end: ev_end });
                    let (id, rel_type) = meta.split_once('\0').unwrap_or(("", ""));
                    record_removal(kind, id.to_string(), rel_type);
                }
            }
            _ => {}
        }
    }

    out.updated_xml = if patches.is_empty() {
        rels_xml.to_string()
    } else {
        patches.apply(rels_xml)?
    };
    Ok(out)
}

/// Strips `r:link` / external tracking-pixel attributes from `<a:blip>` and `<v:imagedata>`,
/// unwraps `<w:hyperlink>` tags and deletes `<a:hlinkClick>`/`<a:hlinkHover>` tags whose dangerous
/// relationships were stripped (preserving inner runs of `<w:hyperlink>`), and strips `<w:control>`
/// tags pointing to stripped ActiveX relationships via `PatchSet`.
pub fn strip_security_refs_in_xml(
    xml: &str,
    tracking_rids: &BTreeSet<String>,
    dangerous_hyperlink_rids: &BTreeSet<String>,
    control_rids: &BTreeSet<String>,
    strip_r_link: bool,
) -> Result<(String, usize, usize), ReviewError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut tracking_refs_stripped = 0usize;
    let mut other_refs_stripped = 0usize;
    let mut depth = 0usize;
    let mut hyperlink_unwrap_stack: Vec<bool> = Vec::new();
    let mut pending_control: Option<(usize, usize)> = None;
    let mut pending_hlink: Option<(usize, usize)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let is_start = matches!(ev, Event::Start(_));
                if is_start {
                    depth += 1;
                }
                if pending_control.is_some() || pending_hlink.is_some() {
                    continue;
                }
                let lname = e.local_name();
                if lname.as_ref() == "hyperlink" {
                    let unwrap = e.attributes().flatten().any(|a| {
                        a.key.as_ref() == "r:id"
                            && dangerous_hyperlink_rids
                                .contains(wordx_span::decode_attr_lossy(&a).trim())
                    });
                    if unwrap {
                        patches.delete(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                        other_refs_stripped += 1;
                    }
                    if is_start {
                        hyperlink_unwrap_stack.push(unwrap);
                    }
                } else if matches!(lname.as_ref(), "hlinkClick" | "hlinkHover")
                    && !dangerous_hyperlink_rids.is_empty()
                {
                    let matches_hlink = e.attributes().flatten().any(|a| {
                        a.key.as_ref() == "r:id"
                            && dangerous_hyperlink_rids
                                .contains(wordx_span::decode_attr_lossy(&a).trim())
                    });
                    if matches_hlink {
                        if is_start {
                            pending_hlink = Some((ev_start, depth));
                        } else {
                            patches.delete(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                            other_refs_stripped += 1;
                        }
                    }
                } else if lname.as_ref() == "control" && !control_rids.is_empty() {
                    let matches_control = e.attributes().flatten().any(|a| {
                        a.key.as_ref() == "r:id"
                            && control_rids.contains(wordx_span::decode_attr_lossy(&a).trim())
                    });
                    if matches_control {
                        if is_start {
                            pending_control = Some((ev_start, depth));
                        } else {
                            patches.delete(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                            other_refs_stripped += 1;
                        }
                    }
                } else if matches!(lname.as_ref(), "blip" | "imagedata") {
                    let decoded_attrs: Vec<(String, String)> = e
                        .attributes()
                        .flatten()
                        .map(|a| {
                            (
                                a.key.as_ref().to_string(),
                                wordx_span::decode_attr_lossy(&a),
                            )
                        })
                        .collect();
                    let tag = &xml[ev_start..ev_end];
                    for attr in scan_tag_attributes(tag) {
                        let decoded_val = decoded_attrs
                            .iter()
                            .find(|(k, _)| k == attr.name)
                            .map(|(_, v)| v.as_str())
                            .unwrap_or(&tag[attr.val_start..attr.val_end]);
                        let remove = (strip_r_link && attr.name == "r:link")
                            || (matches!(attr.name, "r:embed" | "r:id" | "o:relid")
                                && tracking_rids.contains(decoded_val.trim()));
                        if remove {
                            patches.delete(ByteSpan {
                                start: ev_start + attr.ws_start,
                                end: ev_start + attr.attr_end,
                            });
                            tracking_refs_stripped += 1;
                        }
                    }
                }
            }
            Event::End(ref e) => {
                let lname = e.local_name();
                if let Some((start, ctrl_depth)) = pending_control {
                    if depth == ctrl_depth && lname.as_ref() == "control" {
                        patches.delete(ByteSpan { start, end: ev_end });
                        other_refs_stripped += 1;
                        pending_control = None;
                    }
                } else if let Some((start, hl_depth)) = pending_hlink {
                    if depth == hl_depth && matches!(lname.as_ref(), "hlinkClick" | "hlinkHover") {
                        patches.delete(ByteSpan { start, end: ev_end });
                        other_refs_stripped += 1;
                        pending_hlink = None;
                    }
                } else if lname.as_ref() == "hyperlink" {
                    if hyperlink_unwrap_stack.pop() == Some(true) {
                        patches.delete(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    }
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    let updated = if patches.is_empty() {
        xml.to_string()
    } else {
        patches.apply(xml)?
    };
    Ok((updated, tracking_refs_stripped, other_refs_stripped))
}

/// Normalizes macro-enabled WordprocessingML `ContentType` attributes and strips macro `<Override>`/`<Default>`
/// entries in `[Content_Types].xml` via `PatchSet`.
pub fn normalize_macro_enabled_content_types(ct_xml: &str) -> Result<(String, usize), ReviewError> {
    let mut reader = Reader::from_str(ct_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut changed = 0usize;
    let mut depth = 0usize;
    let mut pending_delete: Option<(usize, &'static str, usize)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Empty(ref e) | Event::Start(ref e) => {
                let is_start = matches!(ev, Event::Start(_));
                if is_start {
                    depth += 1;
                }
                if pending_delete.is_some() {
                    continue;
                }
                let lname = e.local_name();
                let target_tag = match lname.as_ref() {
                    "Override" => "Override",
                    "Default" => "Default",
                    _ => continue,
                };
                let Some(decoded_ct) = e
                    .attributes()
                    .flatten()
                    .find(|a| a.key.as_ref() == "ContentType")
                    .map(|a| wordx_span::decode_attr_lossy(&a))
                else {
                    continue;
                };
                let tag = &ct_xml[ev_start..ev_end];
                for attr in scan_tag_attributes(tag) {
                    if attr.name != "ContentType" {
                        continue;
                    }
                    let val = decoded_ct.as_str();
                    let lower = val.to_ascii_lowercase();
                    if lower.contains("vbaproject") || lower.contains("activex") {
                        if is_start {
                            pending_delete = Some((ev_start, target_tag, depth));
                        } else {
                            patches.delete(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                            changed += 1;
                        }
                        break;
                    } else if val.eq_ignore_ascii_case(
                        "application/vnd.ms-word.document.macroEnabled.main+xml",
                    ) {
                        patches.replace(
                            ByteSpan {
                                start: ev_start + attr.val_start,
                                end: ev_start + attr.val_end,
                            },
                            "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml".to_string(),
                        );
                        changed += 1;
                    } else if val.eq_ignore_ascii_case(
                        "application/vnd.ms-word.template.macroEnabledTemplate.main+xml",
                    ) {
                        patches.replace(
                            ByteSpan {
                                start: ev_start + attr.val_start,
                                end: ev_start + attr.val_end,
                            },
                            "application/vnd.openxmlformats-officedocument.wordprocessingml.template.main+xml".to_string(),
                        );
                        changed += 1;
                    }
                }
            }
            Event::End(ref e) => {
                if let Some((del_start, tag_name, del_depth)) = pending_delete {
                    if depth == del_depth && e.local_name().as_ref() == tag_name {
                        patches.delete(ByteSpan {
                            start: del_start,
                            end: ev_end,
                        });
                        changed += 1;
                        pending_delete = None;
                    }
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    let updated = if patches.is_empty() {
        ct_xml.to_string()
    } else {
        patches.apply(ct_xml)?
    };
    Ok((updated, changed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordx_span::DocumentIndex;

    const SAMPLE_CORE: &str = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">"#,
        r#"<dc:title>Confidential Draft</dc:title>"#,
        r#"<dc:creator>Alice Example</dc:creator>"#,
        r#"<cp:keywords>climate, aerosol</cp:keywords>"#,
        r#"<cp:lastModifiedBy>Bob Example</cp:lastModifiedBy>"#,
        r#"<cp:revision>7</cp:revision>"#,
        r#"<dcterms:created xsi:type="dcterms:W3CDTF">2026-01-01T00:00:00Z</dcterms:created>"#,
        r#"</cp:coreProperties>"#,
    );

    const SAMPLE_APP: &str = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">"#,
        r#"<Template>InternalMemo.dotm</Template>"#,
        r#"<Application>Microsoft Macintosh Word</Application>"#,
        r#"<Company>Acme Research Lab</Company>"#,
        r#"<Manager>Dr. Boss</Manager>"#,
        r#"<Pages>12</Pages>"#,
        r#"</Properties>"#,
    );

    #[test]
    fn inspects_and_sanitizes_core_and_app_metadata() {
        let rep = inspect_metadata(Some(SAMPLE_CORE), Some(SAMPLE_APP)).unwrap();
        assert!(rep.has_identifying_metadata);
        assert_eq!(rep.creator.as_deref(), Some("Alice Example"));
        assert_eq!(rep.last_modified_by.as_deref(), Some("Bob Example"));
        assert_eq!(rep.keywords.as_deref(), Some("climate, aerosol"));
        assert_eq!(rep.company.as_deref(), Some("Acme Research Lab"));
        assert_eq!(rep.manager.as_deref(), Some("Dr. Boss"));
        assert_eq!(rep.template.as_deref(), Some("InternalMemo.dotm"));

        let (clean_core, core_cleared) = sanitize_core_xml(SAMPLE_CORE).unwrap();
        assert!(core_cleared.contains(&"creator".to_string()));
        assert!(core_cleared.contains(&"lastModifiedBy".to_string()));
        assert!(core_cleared.contains(&"keywords".to_string()));
        assert!(!clean_core.contains("Alice Example"));
        assert!(!clean_core.contains("Bob Example"));
        assert!(clean_core.contains("2026-01-01T00:00:00Z"));

        let (clean_app, app_cleared) = sanitize_app_xml(SAMPLE_APP).unwrap();
        assert_eq!(app_cleared, vec!["Template", "Company", "Manager"]);
        assert!(!clean_app.contains("Acme Research Lab"));
        assert!(!clean_app.contains("Dr. Boss"));
        assert!(!clean_app.contains("InternalMemo.dotm"));
        assert!(clean_app.contains("<Pages>12</Pages>"));

        let rep2 = inspect_metadata(Some(&clean_core), Some(&clean_app)).unwrap();
        assert!(!rep2.has_identifying_metadata);
    }

    #[test]
    fn sanitize_core_xml_deletes_last_printed_elements_completely() {
        let core_with_non_empty = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            "\n",
            r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">"#,
            "\n  <dc:title>Draft</dc:title>",
            "\n  <cp:lastPrinted>2026-01-01T00:00:00Z</cp:lastPrinted>",
            "\n  <cp:revision>3</cp:revision>",
            "\n</cp:coreProperties>",
        );
        let (clean_non_empty, cleared_non_empty) = sanitize_core_xml(core_with_non_empty).unwrap();
        assert_eq!(
            cleared_non_empty,
            vec!["title".to_string(), "lastPrinted".to_string()]
        );
        assert!(!clean_non_empty.contains("lastPrinted"));
        assert!(!clean_non_empty.contains("2026-01-01T00:00:00Z"));
        assert!(clean_non_empty.contains("<dc:title></dc:title>"));
        assert!(clean_non_empty.contains("\n  <cp:revision>3</cp:revision>"));
        wordx_span::verify_well_formed_xml(&clean_non_empty).unwrap();

        let core_with_self_closing = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/">"#,
            r#"<dc:creator>Alice</dc:creator>"#,
            r#"<cp:lastPrinted/>"#,
            r#"<cp:revision>1</cp:revision>"#,
            r#"</cp:coreProperties>"#,
        );
        let (clean_self_closing, cleared_self_closing) =
            sanitize_core_xml(core_with_self_closing).unwrap();
        assert_eq!(
            cleared_self_closing,
            vec!["creator".to_string(), "lastPrinted".to_string()]
        );
        assert!(!clean_self_closing.contains("lastPrinted"));
        assert!(!clean_self_closing.contains("Alice"));
        assert!(clean_self_closing.contains("<dc:creator></dc:creator>"));
        assert!(clean_self_closing.contains("<cp:revision>1</cp:revision>"));
        wordx_span::verify_well_formed_xml(&clean_self_closing).unwrap();
    }

    #[test]
    fn anonymizes_authors_and_strips_rsids_preserving_text_and_root() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p w:rsidR="00AA1122" w:rsidRDefault="00BB3344">"#,
            r#"<w:ins w:id="1" w:author="Jane Doe" w:date="2026-10-01T00:00:00Z"><w:r w:rsidRPr="00CC5566"><w:t>Literal w:author="keep" and w:rsidR="keep"</w:t></w:r></w:ins>"#,
            r#"</w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let comments = r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:comment w:id="0" w:author="Jane Doe" w:date="2026-10-01T00:00:00Z" w:initials="JD"><w:p><w:r><w:t>Note</w:t></w:r></w:p></w:comment></w:comments>"#;

        let (anon_doc, n_doc) = anonymize_authors_in_xml(doc, "Author & Co").unwrap();
        assert_eq!(n_doc, 1);
        assert!(anon_doc.contains(r#"w:author="Author &amp; Co""#));
        assert!(anon_doc.contains(r#"Literal w:author="keep" and w:rsidR="keep""#));

        let (anon_comments, n_c) = anonymize_authors_in_xml(comments, "Reviewer One").unwrap();
        assert_eq!(n_c, 2);
        assert!(anon_comments.contains(r#"w:author="Reviewer One""#));
        assert!(anon_comments.contains(r#"w:initials="RO""#));

        let (no_rsid, r_cnt) = strip_rsids_in_xml(&anon_doc).unwrap();
        assert_eq!(r_cnt, 3);
        assert!(!no_rsid.contains(r#"w:rsidR="00AA1122""#));
        assert!(!no_rsid.contains(r#"w:rsidRDefault="00BB3344""#));
        assert!(!no_rsid.contains(r#"w:rsidRPr="00CC5566""#));
        assert!(no_rsid.contains(r#"Literal w:author="keep" and w:rsidR="keep""#));

        let idx = DocumentIndex::parse(&no_rsid).unwrap();
        assert_eq!(
            idx.paragraphs[0].final_text,
            r#"Literal w:author="keep" and w:rsidR="keep""#
        );
    }

    #[test]
    fn finds_and_fixes_duplicate_docpr_ids_across_parts_preserving_fallback() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
            r#"<w:body>"#,
            r#"<w:p><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Fig 1"/></wp:inline></w:drawing></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Fig 2"/></wp:inline></w:drawing></w:r></w:p>"#,
            r#"<w:p><mc:AlternateContent><mc:Choice Requires="wps"><w:drawing><wp:inline><wp:docPr id="5" name="Choice"/></wp:inline></w:drawing></mc:Choice><mc:Fallback><w:drawing><wp:inline><wp:docPr id="5" name="Fallback"/></wp:inline></w:drawing></mc:Fallback></mc:AlternateContent></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let hdr = r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"><w:p><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Logo"/></wp:inline></w:drawing></w:r></w:p></w:hdr>"#;

        let dups =
            find_duplicate_docpr_ids(&[("word/document.xml", doc), ("word/header1.xml", hdr)])
                .unwrap();
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].id, "1");
        assert_eq!(dups[0].count, 3);
        assert_eq!(
            dups[0].parts,
            vec![
                "word/document.xml".to_string(),
                "word/header1.xml".to_string(),
            ]
        );

        let fixed = fix_duplicate_docpr_ids_in_parts(&[
            ("word/document.xml", doc),
            ("word/header1.xml", hdr),
        ])
        .unwrap();
        assert_eq!(fixed.total_docpr, 4);
        assert_eq!(fixed.reassigned_count, 2);
        assert_eq!(fixed.updated_parts.len(), 2);

        let doc_fixed = &fixed.updated_parts[0].1;
        let hdr_fixed = &fixed.updated_parts[1].1;
        assert!(doc_fixed.contains(r#"<wp:docPr id="1" name="Fig 1"/>"#));
        assert!(doc_fixed.contains(r#"<wp:docPr id="6" name="Fig 2"/>"#));
        assert!(hdr_fixed.contains(r#"<wp:docPr id="7" name="Logo"/>"#));

        let dups_after = find_duplicate_docpr_ids(&[
            ("word/document.xml", doc_fixed),
            ("word/header1.xml", hdr_fixed),
        ])
        .unwrap();
        assert!(dups_after.is_empty());
    }

    #[test]
    fn audits_and_prunes_unused_media_and_orphaned_rels() {
        let doc_xml = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">"#,
            r#"<w:body><w:p><w:r><w:drawing><a:blip r:embed="rId2"/></w:drawing></w:r></w:p></w:body></w:document>"#,
        );
        let hdr_xml = concat!(
            r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">"#,
            r#"<w:p><w:r><w:drawing><a:blip r:embed="rId1"/></w:drawing></w:r></w:p></w:hdr>"#,
        );
        let doc_rels = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>"#,
            r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/live_doc.png"/>"#,
            r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/orphan_rel.png"/>"#,
            r#"<Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com" TargetMode="External"/>"#,
            r#"</Relationships>"#,
        );
        let hdr_rels = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../word/media/live_hdr.png"/>"#,
            r#"</Relationships>"#,
        );

        let media = vec![
            ("word/media/live_doc.png".to_string(), 100),
            ("word/media/live_hdr.png".to_string(), 200),
            ("word/media/orphan_rel.png".to_string(), 450),
            ("word/media/unlinked_blob.jpg".to_string(), 800),
        ];
        let audit = audit_media_references(
            &media,
            &[
                ("word/document.xml", doc_xml),
                ("word/header1.xml", hdr_xml),
            ],
            &[
                ("word/_rels/document.xml.rels", doc_rels),
                ("word/_rels/header1.xml.rels", hdr_rels),
            ],
        )
        .unwrap();

        assert_eq!(
            audit.referenced_media_parts,
            vec![
                "word/media/live_doc.png".to_string(),
                "word/media/live_hdr.png".to_string(),
            ]
        );
        assert_eq!(
            audit.unused_media_parts,
            vec![
                "word/media/orphan_rel.png".to_string(),
                "word/media/unlinked_blob.jpg".to_string(),
            ]
        );
        assert_eq!(audit.unused_media_bytes, 1250);
        assert_eq!(
            audit.orphaned_media_rels,
            vec![(
                "word/_rels/document.xml.rels".to_string(),
                "rId3".to_string(),
                "word/media/orphan_rel.png".to_string(),
            )]
        );

        let orphan_ids: BTreeSet<String> = ["rId3".to_string()].into_iter().collect();
        let (pruned_rels, removed_rels) =
            prune_unused_media_rels_in_xml(doc_rels, &orphan_ids).unwrap();
        assert_eq!(removed_rels, 1);
        assert!(pruned_rels.contains(r#"Id="rId1""#));
        assert!(pruned_rels.contains(r#"Id="rId2""#));
        assert!(!pruned_rels.contains(r#"Id="rId3""#));
        assert!(pruned_rels.contains(r#"Id="rId4""#));

        let ct_xml = r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="png" ContentType="image/png"/><Override PartName="/word/media/orphan_rel.png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="application/xml"/></Types>"#;
        let removed_set: BTreeSet<String> = audit.unused_media_parts.iter().cloned().collect();
        let (pruned_ct, removed_ct) =
            prune_content_type_overrides_for_parts(ct_xml, &removed_set).unwrap();
        assert_eq!(removed_ct, 1);
        assert!(!pruned_ct.contains("orphan_rel.png"));
        assert!(pruned_ct.contains("/word/document.xml"));
    }

    #[test]
    fn audits_and_strips_dangerous_uris_templates_tracking_links_and_macros() {
        let parts = vec![
            "[Content_Types].xml".to_string(),
            "word/document.xml".to_string(),
            "word/settings.xml".to_string(),
            "word/_rels/document.xml.rels".to_string(),
            "word/_rels/settings.xml.rels".to_string(),
            "word/vbaProject.bin".to_string(),
            "word/activeX/activeX1.xml".to_string(),
        ];
        let ct_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
            r#"<Override PartName="/word/document.xml" ContentType="application/vnd.ms-word.document.macroEnabled.main+xml"/>"#,
            r#"<Override PartName="/word/vbaProject.bin" ContentType="application/vnd.ms-office.vbaProject"/>"#,
            r#"</Types>"#
        );
        let settings_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
            r#"<w:attachedTemplate r:id="rId1"/><w:zoom w:percent="100"/></w:settings>"#
        );
        let settings_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/attachedTemplate" Target="https://evil.example/evil.dotm" TargetMode="External"/></Relationships>"#;
        let doc_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">"#,
            r#"<w:body><w:p><w:hyperlink r:id="rId1"><w:r><w:t>Click</w:t></w:r></w:hyperlink><w:r><a:blip r:link="rId2"/></w:r><w:control r:id="rId4"/></w:p></w:body></w:document>"#
        );
        let doc_rels = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="javascript:alert(1)" TargetMode="External"/>"#,
            r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="https://tracker.example/p.png" TargetMode="External"/>"#,
            r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="\\\\fileserver\\share\\doc.docx" TargetMode="External"/>"#,
            r#"<Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/control" Target="activeX/activeX1.xml"/>"#,
            r#"</Relationships>"#
        );

        let audit = audit_package_security(
            &parts,
            &[
                ("[Content_Types].xml", ct_xml),
                ("word/settings.xml", settings_xml),
                ("word/document.xml", doc_xml),
            ],
            &[
                ("word/_rels/settings.xml.rels", settings_rels),
                ("word/_rels/document.xml.rels", doc_rels),
            ],
        )
        .unwrap();
        assert!(!audit.is_clean);
        assert_eq!(audit.dangerous_rel_uris, 2);
        assert_eq!(audit.external_templates, 1);
        assert_eq!(audit.external_tracking_links, 1);
        assert!(audit.macro_or_activex_parts >= 4);

        let (clean_settings, tmpl_removed) =
            strip_external_template_in_settings(settings_xml).unwrap();
        assert_eq!(tmpl_removed, 1);
        assert!(!clean_settings.contains("attachedTemplate"));
        assert!(clean_settings.contains("w:zoom"));

        let s_rel_res =
            strip_security_rels_in_xml(settings_rels, "word/settings.xml", true, true, true)
                .unwrap();
        assert_eq!(s_rel_res.removed_template_rels, 1);
        assert!(!s_rel_res.updated_xml.contains("evil.dotm"));

        let d_rel_res =
            strip_security_rels_in_xml(doc_rels, "word/document.xml", true, true, true).unwrap();
        assert_eq!(d_rel_res.removed_dangerous_rels, 2);
        assert_eq!(d_rel_res.removed_tracking_rels, 1);
        assert_eq!(d_rel_res.removed_macro_rels, 1);

        let (clean_doc, track_stripped, other_stripped) = strip_security_refs_in_xml(
            doc_xml,
            &d_rel_res.removed_tracking_rids,
            &d_rel_res.removed_hyperlink_rids,
            &d_rel_res.removed_control_rids,
            true,
        )
        .unwrap();
        assert_eq!(track_stripped, 1);
        assert_eq!(other_stripped, 2);
        assert!(!clean_doc.contains("r:link"));
        assert!(!clean_doc.contains("w:hyperlink"));
        assert!(!clean_doc.contains("w:control"));
        assert!(clean_doc.contains("<w:t>Click</w:t>"));

        let (clean_ct, ct_changes) = normalize_macro_enabled_content_types(ct_xml).unwrap();
        assert_eq!(ct_changes, 2);
        assert!(!clean_ct.contains("macroEnabled"));
        assert!(!clean_ct.contains("vbaProject"));
        assert!(clean_ct.contains("wordprocessingml.document.main+xml"));
    }

    #[test]
    fn separates_benign_ole_embeddings_from_macro_and_activex_threats() {
        assert!(is_ole_embedding_part("word/embeddings/oleObject1.bin"));
        assert!(is_ole_embedding_part("/embeddings/oleObject2.BIN"));
        assert!(!is_ole_embedding_part("word/embeddings/chart_data.xlsx"));
        assert!(!is_ole_embedding_part("word/vbaProject.bin"));

        assert!(!is_macro_or_activex_part("word/embeddings/oleObject1.bin"));
        assert!(!is_macro_or_activex_part("embeddings/oleObject2.BIN"));
        assert!(is_macro_or_activex_part("word/vbaProject.bin"));
        assert!(is_macro_or_activex_part("word/vbaData.xml"));
        assert!(is_macro_or_activex_part("word/activeX/activeX1.xml"));
        assert!(is_macro_or_activex_part("word/attachedToolbars.bin"));

        let doc_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body><w:p><w:r><w:t>Embedded equation object</w:t></w:r></w:p></w:body></w:document>"#,
        );
        let ole_rels = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/oleObject" Target="embeddings/oleObject1.bin"/>"#,
            r#"</Relationships>"#,
        );

        let benign_parts = vec![
            "word/document.xml".to_string(),
            "word/_rels/document.xml.rels".to_string(),
            "word/embeddings/oleObject1.bin".to_string(),
        ];
        let benign_audit = audit_package_security(
            &benign_parts,
            &[("word/document.xml", doc_xml)],
            &[("word/_rels/document.xml.rels", ole_rels)],
        )
        .unwrap();
        assert!(benign_audit.is_clean);
        assert_eq!(benign_audit.macro_or_activex_parts, 0);
        assert_eq!(benign_audit.ole_embeddings, 2);
        assert_eq!(benign_audit.findings.len(), 2);
        assert!(
            benign_audit
                .findings
                .iter()
                .all(|f| f.kind == SecurityThreatKind::OleEmbedding)
        );

        let rel_strip =
            strip_security_rels_in_xml(ole_rels, "word/document.xml", true, true, true).unwrap();
        assert_eq!(rel_strip.removed_macro_rels, 0);
        assert!(rel_strip.updated_xml.contains("oleObject1.bin"));

        let mixed_parts = vec![
            "word/document.xml".to_string(),
            "word/_rels/document.xml.rels".to_string(),
            "word/embeddings/oleObject1.bin".to_string(),
            "word/vbaProject.bin".to_string(),
            "word/activeX/activeX1.xml".to_string(),
        ];
        let mixed_rels = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/oleObject" Target="embeddings/oleObject1.bin"/>"#,
            r#"<Relationship Id="rId2" Type="http://schemas.microsoft.com/office/2006/relationships/vbaProject" Target="vbaProject.bin"/>"#,
            r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/control" Target="activeX/activeX1.xml"/>"#,
            r#"</Relationships>"#,
        );
        let mixed_audit = audit_package_security(
            &mixed_parts,
            &[("word/document.xml", doc_xml)],
            &[("word/_rels/document.xml.rels", mixed_rels)],
        )
        .unwrap();
        assert!(!mixed_audit.is_clean);
        assert_eq!(mixed_audit.ole_embeddings, 2);
        assert_eq!(mixed_audit.macro_or_activex_parts, 4);

        let default_rep = SecurityAuditReport::default();
        assert_eq!(default_rep.ole_embeddings, 0);
        assert!(!default_rep.is_clean);
    }

    #[test]
    fn strip_hidden_text_removes_vanish_and_web_hidden_runs_while_preserving_protected_elements() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
            r#"<w:body>"#,
            r#"<w:p>"#,
            r#"<w:pPr><w:rPr><w:vanish/></w:rPr></w:pPr>"#,
            r#"<w:r><w:t>Visible </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vanish/></w:rPr><w:t>SecretNote</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:webHidden/></w:rPr><w:t>WebSecret</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vanish w:val="0"/></w:rPr><w:t>KeptVisible</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vanish/></w:rPr><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"</w:p>"#,
            r#"</w:body></w:document>"#
        );

        let (cleaned, stripped) = strip_hidden_text_in_xml(doc).unwrap();
        assert_eq!(stripped, 4);
        assert!(cleaned.contains("Visible "));
        assert!(cleaned.contains("KeptVisible"));
        assert!(!cleaned.contains("SecretNote"));
        assert!(!cleaned.contains("WebSecret"));
        assert!(cleaned.contains(r#"<w:fldChar w:fldCharType="begin"/>"#));
        let idx = wordx_span::DocumentIndex::parse(&cleaned).unwrap();
        assert!(idx.paragraphs.iter().all(|p| !p.has_hidden_text));
    }

    #[test]
    fn normalize_macro_enabled_content_types_handles_paired_override_and_default_elements() {
        let ct_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
            r#"<Override PartName="/word/document.xml" ContentType="application/vnd.ms-word.document.macroEnabled.main+xml"></Override>"#,
            r#"<Override PartName="/word/vbaProject.bin" ContentType="application/vnd.ms-office.vbaProject"></Override>"#,
            r#"<Override PartName="/word/activeX/activeX1.xml" ContentType="application/vnd.ms-office.activeX+xml"></Override>"#,
            r#"<Default Extension="bin" ContentType="application/vnd.ms-office.vbaProject"></Default>"#,
            r#"<Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"></Override>"#,
            r#"</Types>"#,
        );

        let (clean_ct, changes) = normalize_macro_enabled_content_types(ct_xml).unwrap();
        wordx_span::verify_well_formed_xml(&clean_ct).unwrap();
        assert_eq!(changes, 4);
        assert!(!clean_ct.contains("vbaProject"));
        assert!(!clean_ct.contains("activeX"));
        assert!(!clean_ct.contains("macroEnabled"));
        assert!(clean_ct.contains(
            r#"<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"></Override>"#
        ));
        assert!(clean_ct.contains(
            r#"<Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"></Override>"#
        ));
    }

    #[test]
    fn uri_scheme_allowlist_classifies_external_internal_and_obfuscated_targets() {
        for safe_external in [
            "https://example.org/path?a=1#frag",
            "HTTPS://EXAMPLE.ORG/PATH",
            "http://example.org",
            "mailto:reviewer@example.org",
            "MAILTO:reviewer@example.org",
            "ftp://ftp.example.org/pub/file.txt",
        ] {
            assert_eq!(
                classify_dangerous_rel_uri_for_mode(safe_external, true),
                None,
                "expected allowlisted external URI to pass: {safe_external}"
            );
            assert_eq!(
                classify_dangerous_rel_uri(safe_external),
                None,
                "expected allowlisted URI to pass: {safe_external}"
            );
            assert!(
                classify_dangerous_rel_uri_for_mode(safe_external, false).is_some(),
                "expected URI scheme on internal relationship to be rejected: {safe_external}"
            );
        }

        for safe_schemeless in [
            "styles.xml",
            "media/image1.png",
            "../media/image1.png",
            "../relative/path.html",
            "appendix.pdf",
            "./appendix.pdf",
            "/word/styles.xml",
            "#bookmark",
            "#section",
            "#section:1",
        ] {
            assert_eq!(
                classify_dangerous_rel_uri_for_mode(safe_schemeless, false),
                None,
                "expected internal relative target to pass: {safe_schemeless}"
            );
            assert_eq!(
                classify_dangerous_rel_uri_for_mode(safe_schemeless, true),
                None,
                "expected schemeless external relative/fragment target to pass: {safe_schemeless}"
            );
            assert_eq!(
                classify_dangerous_rel_uri(safe_schemeless),
                None,
                "expected schemeless target to pass default check: {safe_schemeless}"
            );
        }

        for blocked in [
            "search-ms:query=uri-denylist-marker",
            "Search-MS:query=mixed-case",
            "sea\trch-\nms:query=obfuscated",
            "ms-msdt:uri-denylist-marker",
            "MS-MSDT:uri-denylist-marker",
            "mhtml:http://example.org/doc.mht",
            "ms-word:ofe|u|https://example.org/a.docx",
            "ms-excel:ofe|u|https://example.org/a.xlsx",
            "shell:desktop",
            "custom+proto://host/path",
            "javascript:alert(1)",
            "vbscript:msgbox(1)",
            "data:text/html,hi",
            "file:///etc/passwd",
            "smb://fileserver/share",
            r"\\fileserver\share\doc.docx",
            "//fileserver/share/doc.docx",
            r"/\fileserver/share/doc.docx",
            r"\/fileserver/share/doc.docx",
            "/\t/fileserver/share/doc.docx",
            "https://example.org/with\r\ncontrol",
            "../relative/\x00path.html",
            "appendix\n.pdf",
            "#book\x07mark",
        ] {
            assert!(
                classify_dangerous_rel_uri_for_mode(blocked, true).is_some(),
                "expected external target to be blocked: {blocked}"
            );
            assert!(
                classify_dangerous_rel_uri_for_mode(blocked, false).is_some(),
                "expected internal target to be blocked: {blocked}"
            );
            assert!(
                classify_dangerous_rel_uri(blocked).is_some(),
                "expected target to be blocked: {blocked}"
            );
        }
    }

    #[test]
    fn audit_and_strip_enforce_allowlist_while_preserving_relative_and_bookmark_external_rels() {
        let parts = vec![
            "word/document.xml".to_string(),
            "word/_rels/document.xml.rels".to_string(),
        ];
        let doc_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
            r#"<w:body><w:p>"#,
            r#"<w:hyperlink r:id="rId1"><w:r><w:t>SafeWeb</w:t></w:r></w:hyperlink>"#,
            r#"<w:hyperlink r:id="rId2"><w:r><w:t>SafeMail</w:t></w:r></w:hyperlink>"#,
            r#"<w:hyperlink r:id="rId3"><w:r><w:t>SearchMs</w:t></w:r></w:hyperlink>"#,
            r#"<w:hyperlink r:id="rId4"><w:r><w:t>Msdt</w:t></w:r></w:hyperlink>"#,
            r#"<w:hyperlink r:id="rId5"><w:r><w:t>RelExt</w:t></w:r></w:hyperlink>"#,
            r#"<w:hyperlink r:id="rId6"><w:r><w:t>Appendix</w:t></w:r></w:hyperlink>"#,
            r#"<w:hyperlink r:id="rId7"><w:r><w:t>Bookmark</w:t></w:r></w:hyperlink>"#,
            r#"<w:hyperlink r:id="rId8"><w:r><w:t>CtrlChar</w:t></w:r></w:hyperlink>"#,
            r#"</w:p></w:body></w:document>"#,
        );
        let doc_rels = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId0" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/docs" TargetMode="External"/>"#,
            r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="mailto:team@example.org" TargetMode="External"/>"#,
            r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="search-ms:query=uri-denylist-marker" TargetMode="External"/>"#,
            r#"<Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="ms-msdt:uri-denylist-marker" TargetMode="External"/>"#,
            r#"<Relationship Id="rId5" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="../relative/path.html" TargetMode="External"/>"#,
            r#"<Relationship Id="rId6" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="appendix.pdf" TargetMode="External"/>"#,
            r##"<Relationship Id="rId7" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="#bookmark" TargetMode="External"/>"##,
            r#"<Relationship Id="rId8" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="appendix&#x0a;.pdf" TargetMode="External"/>"#,
            r#"</Relationships>"#,
        );

        let audit = audit_package_security(
            &parts,
            &[("word/document.xml", doc_xml)],
            &[("word/_rels/document.xml.rels", doc_rels)],
        )
        .unwrap();
        assert!(!audit.is_clean);
        assert_eq!(audit.dangerous_rel_uris, 3);

        let stripped =
            strip_security_rels_in_xml(doc_rels, "word/document.xml", false, false, true).unwrap();
        assert_eq!(stripped.removed_dangerous_rels, 3);
        assert!(stripped.removed_hyperlink_rids.contains("rId3"));
        assert!(stripped.removed_hyperlink_rids.contains("rId4"));
        assert!(stripped.removed_hyperlink_rids.contains("rId8"));
        assert!(!stripped.removed_hyperlink_rids.contains("rId5"));
        assert!(!stripped.removed_hyperlink_rids.contains("rId6"));
        assert!(!stripped.removed_hyperlink_rids.contains("rId7"));
        assert!(stripped.updated_xml.contains("styles.xml"));
        assert!(stripped.updated_xml.contains("https://example.org/docs"));
        assert!(stripped.updated_xml.contains("mailto:team@example.org"));
        assert!(stripped.updated_xml.contains("../relative/path.html"));
        assert!(stripped.updated_xml.contains("appendix.pdf"));
        assert!(stripped.updated_xml.contains("#bookmark"));
        assert!(!stripped.updated_xml.contains("search-ms:"));
        assert!(!stripped.updated_xml.contains("ms-msdt:"));
        assert!(!stripped.updated_xml.contains("appendix&#x0a;.pdf"));

        let after_audit = audit_package_security(
            &parts,
            &[("word/document.xml", doc_xml)],
            &[("word/_rels/document.xml.rels", &stripped.updated_xml)],
        )
        .unwrap();
        assert!(after_audit.is_clean);
        assert_eq!(after_audit.dangerous_rel_uris, 0);
    }
}
