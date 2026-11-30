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
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                stack.push((name, String::new()));
            }
            Ok(Event::Text(ref e)) => {
                if let Some((_, buf)) = stack.last_mut() {
                    if let Ok(t) = e.unescape() {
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
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let local = name.rsplit(':').next().unwrap_or(&name).to_string();
                if active_target.is_none() && target_locals.contains(&local.as_str()) {
                    active_target = Some((local, depth, ev_end));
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

/// Clears personal/identifying properties in `docProps/core.xml` (`creator`,
/// `lastModifiedBy`, `keywords`, `title`, `subject`, `description`, `category`,
/// `contentStatus`, `lastPrinted`) using surgical byte-span patches.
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
        "lastPrinted",
    ];
    clear_xml_elements_by_local_name(core_xml, CORE_FIELDS)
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

fn strip_tags_by_local_name_matching<F>(
    xml: &str,
    local_name: &[u8],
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
                            String::from_utf8_lossy(a.key.as_ref()).into_owned(),
                            String::from_utf8_lossy(&a.value).into_owned(),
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
                            String::from_utf8_lossy(a.key.as_ref()).into_owned(),
                            String::from_utf8_lossy(&a.value).into_owned(),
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
pub fn find_duplicate_docpr_ids(parts: &[(&str, &str)]) -> Result<Vec<DocPrDuplicate>, ReviewError> {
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
                    if e.name().as_ref() == b"mc:Fallback" {
                        fallback_depth += 1;
                        continue;
                    }
                    if fallback_depth == 0 && e.local_name().as_ref() == b"docPr" {
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == b"id" {
                                let id = String::from_utf8_lossy(&attr.value).trim().to_string();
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
                    if fallback_depth == 0 && e.local_name().as_ref() == b"docPr" {
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == b"id" {
                                let id = String::from_utf8_lossy(&attr.value).trim().to_string();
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
                Event::End(ref e) if e.name().as_ref() == b"mc:Fallback" => {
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

/// Reassigns colliding `<wp:docPr id="..."/>` identifiers sequentially across `parts` via `PatchSet`.
pub fn fix_duplicate_docpr_ids_in_parts(
    parts: &[(&str, &str)],
) -> Result<DocPrFixReport, ReviewError> {
    let duplicates_found = find_duplicate_docpr_ids(parts)?;

    let mut used_ids: BTreeSet<String> = BTreeSet::new();
    let mut max_numeric_id = 0u64;
    for &(_, xml) in parts {
        let mut reader = Reader::from_str(xml);
        loop {
            match reader
                .read_event()
                .map_err(|e| ReviewError::Xml(e.to_string()))?
            {
                Event::Eof => break,
                Event::Start(ref e) | Event::Empty(ref e) if e.local_name().as_ref() == b"docPr" => {
                    for attr in e.attributes().flatten() {
                        if attr.key.local_name().as_ref() == b"id" {
                            let id = String::from_utf8_lossy(&attr.value).trim().to_string();
                            if !id.is_empty() {
                                if let Ok(n) = id.parse::<u64>() {
                                    max_numeric_id = max_numeric_id.max(n);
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
    let mut next_id = max_numeric_id.saturating_add(1).max(1);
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

            let is_docpr = match ev {
                Event::Eof => break,
                Event::Start(ref e) => {
                    if e.name().as_ref() == b"mc:Fallback" {
                        fallback_depth += 1;
                        false
                    } else {
                        fallback_depth == 0 && e.local_name().as_ref() == b"docPr"
                    }
                }
                Event::Empty(ref e) => fallback_depth == 0 && e.local_name().as_ref() == b"docPr",
                Event::End(ref e) => {
                    if e.name().as_ref() == b"mc:Fallback" {
                        fallback_depth = fallback_depth.saturating_sub(1);
                    }
                    false
                }
                _ => false,
            };

            if !is_docpr {
                continue;
            }
            total_docpr += 1;
            if duplicates_found.is_empty() {
                continue;
            }

            let tag = &xml[ev_start..ev_end];
            for attr in scan_tag_attributes(tag) {
                if attr.name == "id" || attr.name.ends_with(":id") {
                    let raw_id = tag[attr.val_start..attr.val_end].trim();
                    if !raw_id.is_empty() && !seen_ids.insert(raw_id.to_string()) {
                        while used_ids.contains(&next_id.to_string()) {
                            next_id = next_id.saturating_add(1);
                        }
                        let assigned = next_id.to_string();
                        next_id = next_id.saturating_add(1);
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
                    }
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

/// Resolves a relationship `Target` relative to `owner_part` into a normalized archive path.
pub fn resolve_rel_target(owner_part: &str, target: &str) -> String {
    let no_frag = target.split('#').next().unwrap_or(target);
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
                    let key = String::from_utf8_lossy(attr.key.as_ref());
                    if key.starts_with("r:") || key == "o:relid" {
                        let val = String::from_utf8_lossy(&attr.value).trim().to_string();
                        if !val.is_empty() {
                            ids.insert(val);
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
    let mut rids_by_part: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for &(part_name, xml) in xml_parts {
        let norm = part_name
            .replace('\\', "/")
            .trim_start_matches('/')
            .to_string();
        let ids = collect_part_rel_ids(xml)?;
        rids_by_part.insert(norm, ids);
    }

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
                    if e.local_name().as_ref() == b"Relationship" =>
                {
                    let mut id = None;
                    let mut target = None;
                    let mut is_external = false;
                    for attr in e.attributes().flatten() {
                        match attr.key.as_ref() {
                            b"Id" => {
                                id = Some(String::from_utf8_lossy(&attr.value).trim().to_string());
                            }
                            b"Target" => {
                                target =
                                    Some(String::from_utf8_lossy(&attr.value).trim().to_string());
                            }
                            b"TargetMode" => {
                                is_external = String::from_utf8_lossy(&attr.value)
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
                    let resolved = resolve_rel_target(&owner_part, &target);
                    if resolved.starts_with("word/media/") {
                        if live_rids.is_some_and(|set| set.contains(&id)) {
                            if media_sizes.contains_key(&resolved) {
                                referenced_media.insert(resolved);
                            }
                        } else {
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
    strip_tags_by_local_name_matching(rels_xml, b"Relationship", |attrs| {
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
    strip_tags_by_local_name_matching(ct_xml, b"Override", |attrs| {
        attrs.iter().any(|(k, v)| {
            k == "PartName" && removed_parts.contains(v.trim().trim_start_matches('/'))
        })
    })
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

        let dups = find_duplicate_docpr_ids(&[
            ("word/document.xml", doc),
            ("word/header1.xml", hdr),
        ])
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
}
