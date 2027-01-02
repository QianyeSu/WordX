use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use wordx_bridge::{
    FieldSyncBridgeReport, WordBridge, probe_zotero_connector, render_pdf_pages, select_bridge,
};
use wordx_cite::{
    PreviewCiteStyle, SyncPreviewReport, read_zotero_prefs, redact_home_path,
    resolve_journal_style, resolve_journal_style_slug_or_uri, resolve_zotero_port,
    validate_citations,
};
use wordx_omml::strip_outer_math_delimiters;
use wordx_pkg::{DocxPackage, SaveOptions, sha256_file_hex};
use wordx_review::{
    AddBookmarkResult, AddHyperlinkResult, AddListOptions, AddNoteResult, BrokenHyperlink,
    ChartInfo, ChartSummary, ChartUpdateReport, ChartUpdateSpec, ConvertNotesResult,
    DeleteBookmarkResult, ExportMarkdownExtOptions, ExportMarkdownOptions, FrontMatterSyncOptions,
    FrontMatterSyncReport, LintProfile, ListItemInput, ListKind, MarkdownView, MathEditReport,
    MathEntry, MathSelector, MediaAuditReport, MetaGetReport, MetaSetResult, MetaSetSpec,
    MetadataReport, NestedXlsxPackage, NoteKind, NoteNumberFormat, NotePropsSpec, NoteRestart,
    NumberedEqLayout, NumberedEqOptions, NumberedEqReport, ParaSelector, RestartListResult,
    ReviewError, SanitizeReport, ScopeQuery, SdtSelector, SdtSetReport, SecurityAuditReport,
    SetNotePropsResult, SplitByKind, SplitOptions, SplitPackageWrite, SplitReport,
    SplitSliceOutput, StyleImportOptions, StyleImportReport, TocSyncReport, UpdateHyperlinkOptions,
    UpdateHyperlinkResult, XrefSyncReport, add_bookmark, add_hyperlink, add_list_items_with_opts,
    add_note, anonymize_authors_in_xml, apply_meta_set, audit_media_references,
    audit_package_security, convert_note, delete_bookmark, delete_math_span, delete_note_with_opts,
    ensure_notes_in_content_types, ensure_notes_in_rels, ensure_styles_in_content_types,
    ensure_styles_in_rels, export_markdown_with_ext_opts, fix_duplicate_docpr_ids_in_parts,
    import_styles_xml, insert_numbered_equation, inspect_chart, inspect_full_metadata,
    inspect_metadata, is_macro_or_activex_part, list_bookmarks, list_charts, list_hyperlinks,
    list_math_spans, list_notes, list_numbered_paragraphs, normalize_macro_enabled_content_types,
    parse_csv_f64_values, parse_csv_strings, prune_content_type_overrides_for_parts,
    prune_unused_media_rels_in_xml, replace_math_span, resolve_paragraph,
    resolve_section_para_range, restart_list_range, sanitize_app_xml, sanitize_core_xml, sdt_get,
    sdt_list, sdt_set, set_note_props, source_part_for_rels, split_package,
    strip_external_template_in_settings, strip_hidden_text_in_xml, strip_rsids_in_xml,
    strip_security_refs_in_xml, strip_security_rels_in_xml, sync_front_matter_paragraphs,
    sync_native_xrefs, sync_toc_fields, update_chart_data, update_hyperlink,
};
use wordx_span::{
    DocumentIndex, PatchSet, ensure_update_fields, remove_update_fields, strip_dirty_field_attrs,
};

use crate::commands::{
    CommitOptions, PkgStore, commit_package, natural_part_sort_key, parse_range,
    rels_part_for_source, resolve_part_path,
};
use crate::figure_cmds::enable_update_fields_in_settings;
use crate::output::{
    WriteHashes, emit_write_json, emit_write_json_with_hashes, escape_terminal_multiline,
    escape_terminal_text, write_stdout_str,
};

pub(crate) fn expand_self_closing_root_tag(xml: &str, root_tag: &str) -> String {
    let mut reader = quick_xml::Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(ev) => ev,
            Err(_) => break,
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            quick_xml::events::Event::Eof => break,
            quick_xml::events::Event::Start(_) => depth += 1,
            quick_xml::events::Event::Empty(ref e)
                if depth == 0 && e.name().as_ref() == root_tag =>
            {
                let raw = &xml[ev_start..ev_end];
                if let Some(prefix) = raw.strip_suffix("/>") {
                    let mut out = String::with_capacity(xml.len() + root_tag.len() + 3);
                    out.push_str(&xml[..ev_start]);
                    out.push_str(prefix.trim_end());
                    out.push('>');
                    out.push_str(&format!("</{root_tag}>"));
                    out.push_str(&xml[ev_end..]);
                    return out;
                }
                break;
            }
            quick_xml::events::Event::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    xml.to_string()
}

fn ensure_doc_rels_xml(pkg: &DocxPackage) -> Result<(String, bool), String> {
    const REL_PATH: &str = "word/_rels/document.xml.rels";
    if pkg.has_part(REL_PATH) {
        let raw = pkg.read_part_string(REL_PATH).map_err(|e| e.to_string())?;
        let expanded = expand_self_closing_root_tag(&raw, "Relationships");
        let changed = expanded != raw;
        Ok((expanded, changed))
    } else {
        Ok((
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#.to_string(),
            true,
        ))
    }
}

fn ensure_content_types_xml(pkg: &DocxPackage) -> Result<Option<(String, bool)>, String> {
    if !pkg.has_part("[Content_Types].xml") {
        return Ok(None);
    }
    let raw = pkg
        .read_part_string("[Content_Types].xml")
        .map_err(|e| e.to_string())?;
    let expanded = expand_self_closing_root_tag(&raw, "Types");
    let changed = expanded != raw;
    Ok(Some((expanded, changed)))
}

fn count_untracked_r_link_refs(xml: &str, tracked_rids: &BTreeSet<String>) -> usize {
    let mut reader = quick_xml::Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut count = 0usize;
    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Eof) | Err(_) => break,
            Ok(quick_xml::events::Event::Start(ref e))
            | Ok(quick_xml::events::Event::Empty(ref e))
                if matches!(e.local_name().as_ref(), "blip" | "imagedata") =>
            {
                for attr in e.attributes().flatten() {
                    if attr.key.as_ref() == "r:link" {
                        let val = wordx_span::decode_attr_lossy(&attr);
                        if !tracked_rids.contains(val.trim()) {
                            count += 1;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    count
}

fn note_rels_part_path(kind: NoteKind) -> &'static str {
    match kind {
        NoteKind::Footnote => "word/_rels/footnotes.xml.rels",
        NoteKind::Endnote => "word/_rels/endnotes.xml.rels",
    }
}

fn note_element_tag(kind: NoteKind) -> &'static str {
    match kind {
        NoteKind::Footnote => "w:footnote",
        NoteKind::Endnote => "w:endnote",
    }
}

struct ParsedRelRecord {
    id: String,
    rel_type: String,
    target: String,
    target_mode: Option<String>,
    span: wordx_span::ByteSpan,
}

fn parse_rel_records(rels_xml: &str) -> Result<Vec<ParsedRelRecord>, String> {
    let mut reader = quick_xml::Reader::from_str(rels_xml);
    reader.config_mut().trim_text(false);
    let mut out = Vec::new();
    let mut active: Option<(usize, ParsedRelRecord)> = None;
    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| e.to_string())?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            quick_xml::events::Event::Eof => break,
            quick_xml::events::Event::Start(ref e) | quick_xml::events::Event::Empty(ref e)
                if e.local_name().as_ref() == "Relationship" =>
            {
                let is_start = matches!(ev, quick_xml::events::Event::Start(_));
                let mut id = String::new();
                let mut rel_type = String::new();
                let mut target = String::new();
                let mut target_mode = None;
                for attr in e.attributes().flatten() {
                    let val = wordx_span::decode_attr_lossy(&attr);
                    match attr.key.as_ref() {
                        "Id" => id = val,
                        "Type" => rel_type = val,
                        "Target" => target = val,
                        "TargetMode" => target_mode = Some(val),
                        _ => {}
                    }
                }
                let rec = ParsedRelRecord {
                    id,
                    rel_type,
                    target,
                    target_mode,
                    span: wordx_span::ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    },
                };
                if is_start {
                    active = Some((ev_start, rec));
                } else {
                    out.push(rec);
                }
            }
            quick_xml::events::Event::End(ref e) if e.local_name().as_ref() == "Relationship" => {
                if let Some((start, mut rec)) = active.take() {
                    rec.span = wordx_span::ByteSpan { start, end: ev_end };
                    out.push(rec);
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn collect_rel_ids_from_notes(
    notes_xml: &str,
    note_tag: &str,
    only_note_ids: Option<&HashSet<u64>>,
) -> Result<BTreeSet<String>, String> {
    let mut ids = BTreeSet::new();
    let mut reader = quick_xml::Reader::from_str(notes_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut active_note: Option<(usize, bool)> = None;
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            quick_xml::events::Event::Eof => break,
            quick_xml::events::Event::Start(ref e) => {
                depth += 1;
                if e.name().as_ref() == note_tag && active_note.is_none() {
                    let include = match only_note_ids {
                        Some(set) => e
                            .attributes()
                            .flatten()
                            .find(|a| a.key.as_ref() == "w:id")
                            .and_then(|a| {
                                wordx_span::decode_attr_lossy(&a).trim().parse::<u64>().ok()
                            })
                            .is_some_and(|id| set.contains(&id)),
                        None => true,
                    };
                    active_note = Some((depth, include));
                } else if active_note.is_some_and(|(_, inc)| inc) {
                    for attr in e.attributes().flatten() {
                        let k = attr.key.as_ref();
                        if k.starts_with("r:") || k == "o:relid" {
                            let val = wordx_span::decode_attr_lossy(&attr).trim().to_string();
                            if !val.is_empty() {
                                ids.insert(val);
                            }
                        }
                    }
                }
            }
            quick_xml::events::Event::Empty(ref e) => {
                if active_note.is_some_and(|(_, inc)| inc) {
                    for attr in e.attributes().flatten() {
                        let k = attr.key.as_ref();
                        if k.starts_with("r:") || k == "o:relid" {
                            let val = wordx_span::decode_attr_lossy(&attr).trim().to_string();
                            if !val.is_empty() {
                                ids.insert(val);
                            }
                        }
                    }
                }
            }
            quick_xml::events::Event::End(ref e) => {
                if let Some((nd, _)) = active_note
                    && depth == nd
                    && e.name().as_ref() == note_tag
                {
                    active_note = None;
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    Ok(ids)
}

fn rewrite_note_rel_ids(
    notes_xml: &str,
    note_tag: &str,
    target_note_ids: &HashSet<u64>,
    rid_map: &BTreeMap<String, String>,
) -> Result<String, String> {
    if rid_map.is_empty() {
        return Ok(notes_xml.to_string());
    }
    let mut reader = quick_xml::Reader::from_str(notes_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut depth = 0usize;
    let mut active_note: Option<(usize, bool)> = None;
    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| e.to_string())?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            quick_xml::events::Event::Eof => break,
            quick_xml::events::Event::Start(ref e) => {
                depth += 1;
                if e.name().as_ref() == note_tag && active_note.is_none() {
                    let include = e
                        .attributes()
                        .flatten()
                        .find(|a| a.key.as_ref() == "w:id")
                        .and_then(|a| wordx_span::decode_attr_lossy(&a).trim().parse::<u64>().ok())
                        .is_some_and(|id| target_note_ids.contains(&id));
                    active_note = Some((depth, include));
                } else if active_note.is_some_and(|(_, inc)| inc) {
                    patch_tag_rids(
                        &notes_xml[ev_start..ev_end],
                        ev_start,
                        rid_map,
                        &mut patches,
                    );
                }
            }
            quick_xml::events::Event::Empty(_) => {
                if active_note.is_some_and(|(_, inc)| inc) {
                    patch_tag_rids(
                        &notes_xml[ev_start..ev_end],
                        ev_start,
                        rid_map,
                        &mut patches,
                    );
                }
            }
            quick_xml::events::Event::End(ref e) => {
                if let Some((nd, _)) = active_note
                    && depth == nd
                    && e.name().as_ref() == note_tag
                {
                    active_note = None;
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    patches.apply(notes_xml).map_err(|e| e.to_string())
}

fn patch_tag_rids(
    tag: &str,
    tag_offset: usize,
    rid_map: &BTreeMap<String, String>,
    patches: &mut PatchSet,
) {
    let mut reader = quick_xml::Reader::from_str(tag);
    reader.config_mut().trim_text(false);
    let mut decoded = BTreeMap::new();
    if let Ok(quick_xml::events::Event::Start(ref e)) | Ok(quick_xml::events::Event::Empty(ref e)) =
        reader.read_event()
    {
        for attr in e.attributes().flatten() {
            let k = attr.key.as_ref();
            if k.starts_with("r:") || k == "o:relid" {
                decoded.insert(k.to_string(), wordx_span::decode_attr_lossy(&attr));
            }
        }
    }
    if decoded.is_empty() {
        return;
    }
    for (name, val_start, val_end) in crate::commands::collect_open_tag_attr_value_spans(tag) {
        if let Some(old_val) = decoded.get(name)
            && let Some(new_val) = rid_map.get(old_val.trim())
        {
            patches.replace(
                wordx_span::ByteSpan {
                    start: tag_offset + val_start,
                    end: tag_offset + val_end,
                },
                wordx_span::escape_xml_attr(new_val),
            );
        }
    }
}

fn migrate_note_rels_on_convert(
    pkg: &mut DocxPackage,
    from_kind: NoteKind,
    to_kind: NoteKind,
    updated_source_notes_xml: &str,
    updated_dest_notes_xml: &str,
    converted_new_ids: &[u64],
) -> Result<Option<String>, String> {
    let from_rels_path = note_rels_part_path(from_kind);
    if !pkg.has_part(from_rels_path) {
        return Ok(None);
    }
    let new_id_set: HashSet<u64> = converted_new_ids.iter().copied().collect();
    let used_by_converted = collect_rel_ids_from_notes(
        updated_dest_notes_xml,
        note_element_tag(to_kind),
        Some(&new_id_set),
    )?;
    if used_by_converted.is_empty() {
        return Ok(None);
    }

    let from_rels_xml = pkg
        .read_part_string(from_rels_path)
        .map_err(|e| e.to_string())?;
    let from_records = parse_rel_records(&from_rels_xml)?;
    let still_used_in_source =
        collect_rel_ids_from_notes(updated_source_notes_xml, note_element_tag(from_kind), None)?;

    let to_rels_path = note_rels_part_path(to_kind);
    let mut to_rels_xml = if pkg.has_part(to_rels_path) {
        let raw = pkg
            .read_part_string(to_rels_path)
            .map_err(|e| e.to_string())?;
        expand_self_closing_root_tag(&raw, "Relationships")
    } else {
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#.to_string()
    };
    let to_records = parse_rel_records(&to_rels_xml)?;
    let mut used_dest_ids: BTreeSet<String> = to_records.iter().map(|r| r.id.clone()).collect();
    let mut next_rid_num = to_records
        .iter()
        .filter_map(|r| {
            r.id.strip_prefix("rId")
                .and_then(|d| d.parse::<usize>().ok())
        })
        .max()
        .unwrap_or(0)
        + 1;

    let mut rid_remap = BTreeMap::new();
    let mut new_rel_tags = String::new();
    let mut from_patches = PatchSet::new();

    for rec in &from_records {
        if !used_by_converted.contains(&rec.id) {
            continue;
        }
        if let Some(existing) = to_records.iter().find(|d| {
            d.rel_type == rec.rel_type && d.target == rec.target && d.target_mode == rec.target_mode
        }) {
            if existing.id != rec.id {
                rid_remap.insert(rec.id.clone(), existing.id.clone());
            }
        } else {
            let dest_id = if !used_dest_ids.contains(&rec.id) {
                used_dest_ids.insert(rec.id.clone());
                rec.id.clone()
            } else {
                while used_dest_ids.contains(&format!("rId{next_rid_num}")) {
                    next_rid_num += 1;
                }
                let allocated = format!("rId{next_rid_num}");
                next_rid_num += 1;
                used_dest_ids.insert(allocated.clone());
                rid_remap.insert(rec.id.clone(), allocated.clone());
                allocated
            };
            let tm = rec
                .target_mode
                .as_deref()
                .map(|m| format!(r#" TargetMode="{}""#, wordx_span::escape_xml_attr(m)))
                .unwrap_or_default();
            new_rel_tags.push_str(&format!(
                r#"<Relationship Id="{}" Type="{}" Target="{}"{tm}/>"#,
                wordx_span::escape_xml_attr(&dest_id),
                wordx_span::escape_xml_attr(&rec.rel_type),
                wordx_span::escape_xml_attr(&rec.target)
            ));
        }

        if !still_used_in_source.contains(&rec.id) {
            from_patches.delete(rec.span);
        }
    }

    if !new_rel_tags.is_empty() {
        let close_pos = to_rels_xml
            .rfind("</Relationships>")
            .ok_or_else(|| format!("invalid {to_rels_path}: missing </Relationships>"))?;
        to_rels_xml.insert_str(close_pos, &new_rel_tags);
        pkg.set_part_string(to_rels_path, &to_rels_xml);
    }
    if !from_patches.is_empty() {
        let updated_from = from_patches
            .apply(&from_rels_xml)
            .map_err(|e| e.to_string())?;
        pkg.set_part_string(from_rels_path, &updated_from);
    }
    if rid_remap.is_empty() {
        Ok(None)
    } else {
        Ok(Some(rewrite_note_rel_ids(
            updated_dest_notes_xml,
            note_element_tag(to_kind),
            &new_id_set,
            &rid_remap,
        )?))
    }
}

pub fn cmd_footnote_list(path: &Path, endnote: bool, json_out: bool) -> Result<(), String> {
    let kind = if endnote {
        NoteKind::Endnote
    } else {
        NoteKind::Footnote
    };
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let items = if pkg.has_part(kind.part_path()) {
        let notes_xml = pkg
            .read_part_string(kind.part_path())
            .map_err(|e| e.to_string())?;
        let doc_xml = pkg
            .read_part_string("word/document.xml")
            .map_err(|e| e.to_string())?;
        list_notes(&notes_xml, &doc_xml, kind).map_err(|e| e.to_string())?
    } else {
        Vec::new()
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&items).map_err(|e| e.to_string())?
        );
    } else if items.is_empty() {
        let label = if endnote { "endnotes" } else { "footnotes" };
        println!("No {label} found.");
    } else {
        for n in items {
            let loc = n
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "unreferenced".to_string());
            println!("[#{} | {}] {}", n.id, loc, escape_terminal_text(&n.text));
        }
    }
    Ok(())
}

pub fn apply_footnote_add(
    pkg: &mut DocxPackage,
    para: Option<&str>,
    anchor: Option<&str>,
    after: Option<&str>,
    text: &str,
    endnote: bool,
) -> Result<AddNoteResult, String> {
    let kind = if endnote {
        NoteKind::Endnote
    } else {
        NoteKind::Footnote
    };
    let selector = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let existing_notes = if pkg.has_part(kind.part_path()) {
        Some(
            pkg.read_part_string(kind.part_path())
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let res = add_note(
        &doc_xml,
        existing_notes.as_deref(),
        &selector,
        after,
        text,
        kind,
    )
    .map_err(|e| e.to_string())?;

    pkg.set_part_string("word/document.xml", &res.updated_doc_xml);
    pkg.set_part_string(kind.part_path(), &res.updated_notes_xml);

    if let Some((ct, ct_expanded)) = ensure_content_types_xml(pkg)? {
        let (ct2, changed) = ensure_notes_in_content_types(&ct, kind).map_err(|e| e.to_string())?;
        if changed || ct_expanded {
            pkg.set_part_string("[Content_Types].xml", &ct2);
        }
    }
    let had_doc_rels = pkg.has_part("word/_rels/document.xml.rels");
    let (rels, rels_expanded) = ensure_doc_rels_xml(pkg)?;
    let (rels2, changed) = ensure_notes_in_rels(&rels, kind).map_err(|e| e.to_string())?;
    if !had_doc_rels || rels_expanded || changed {
        pkg.set_part_string("word/_rels/document.xml.rels", &rels2);
    }

    Ok(res)
}

#[derive(Debug, Serialize)]
pub struct NoteAddCliReport {
    pub id: u64,
    pub kind: NoteKind,
    pub para_idx: usize,
    pub dry_run: bool,
    pub destination: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_footnote_add(
    input: &Path,
    output: Option<&Path>,
    para: Option<&str>,
    anchor: Option<&str>,
    after: Option<&str>,
    text: &str,
    endnote: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_footnote_add(&mut pkg, para, anchor, after, text, endnote)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let out_rep = NoteAddCliReport {
        id: res.id,
        kind: res.kind,
        para_idx: res.para_idx,
        dry_run: save_rep.is_none(),
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };

    if json_out {
        emit_write_json(&out_rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let label = if endnote { "endnote" } else { "footnote" };
        println!(
            "{prefix} Added {label} #{} in p{}{}",
            out_rep.id,
            out_rep.para_idx,
            out_rep
                .destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn apply_footnote_delete_with_opts(
    pkg: &mut DocxPackage,
    id: u64,
    endnote: bool,
    allow_citation_delete: bool,
) -> Result<(), String> {
    let kind = if endnote {
        NoteKind::Endnote
    } else {
        NoteKind::Footnote
    };
    if !pkg.has_part(kind.part_path()) {
        return Err(format!("document has no {}", kind.part_path()));
    }
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let notes_xml = pkg
        .read_part_string(kind.part_path())
        .map_err(|e| e.to_string())?;
    let (updated_doc, updated_notes) =
        delete_note_with_opts(&doc_xml, &notes_xml, id, kind, allow_citation_delete)
            .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated_doc);
    pkg.set_part_string(kind.part_path(), &updated_notes);
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct NoteDeleteCliReport {
    pub id: u64,
    pub kind: NoteKind,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn cmd_footnote_delete(
    input: &Path,
    output: Option<&Path>,
    id: u64,
    endnote: bool,
    allow_citation_delete: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    apply_footnote_delete_with_opts(&mut pkg, id, endnote, allow_citation_delete)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let out_rep = NoteDeleteCliReport {
        id,
        kind: if endnote {
            NoteKind::Endnote
        } else {
            NoteKind::Footnote
        },
        dry_run: save_rep.is_none(),
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };

    if json_out {
        emit_write_json(&out_rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let label = if endnote { "endnote" } else { "footnote" };
        println!(
            "{prefix} Deleted {label} #{id}{}",
            out_rep
                .destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub(crate) fn ensure_settings_part_registered(pkg: &mut DocxPackage) -> Result<(), String> {
    if let Some((ct_xml, expanded)) = ensure_content_types_xml(pkg)? {
        let mut has_settings_override = false;
        let mut reader = quick_xml::Reader::from_str(&ct_xml);
        loop {
            match reader.read_event() {
                Ok(quick_xml::events::Event::Eof) => break,
                Ok(quick_xml::events::Event::Start(ref e))
                | Ok(quick_xml::events::Event::Empty(ref e))
                    if e.local_name().as_ref() == "Override" =>
                {
                    if e.attributes().flatten().any(|a| {
                        a.key.as_ref() == "PartName"
                            && wordx_span::decode_attr_lossy(&a) == "/word/settings.xml"
                    }) {
                        has_settings_override = true;
                        break;
                    }
                }
                Err(e) => return Err(e.to_string()),
                _ => {}
            }
        }
        if !has_settings_override {
            let close_pos = ct_xml
                .rfind("</Types>")
                .ok_or_else(|| "invalid [Content_Types].xml: missing </Types>".to_string())?;
            let mut patches = PatchSet::new();
            patches.insert_at(
                close_pos,
                r#"<Override PartName="/word/settings.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml"/>"#,
            );
            let updated_ct = patches.apply(&ct_xml).map_err(|e| e.to_string())?;
            pkg.set_part_string("[Content_Types].xml", &updated_ct);
        } else if expanded {
            pkg.set_part_string("[Content_Types].xml", &ct_xml);
        }
    }

    let rels_path = "word/_rels/document.xml.rels";
    let settings_rel_type =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings";
    let had_rels = pkg.has_part(rels_path);
    let (rels_xml, expanded) = ensure_doc_rels_xml(pkg)?;
    let mut existing_ids = BTreeSet::new();
    let mut has_settings_rel = false;
    let mut reader = quick_xml::Reader::from_str(&rels_xml);
    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Eof) => break,
            Ok(quick_xml::events::Event::Start(ref e))
            | Ok(quick_xml::events::Event::Empty(ref e))
                if e.local_name().as_ref() == "Relationship" =>
            {
                for attr in e.attributes().flatten() {
                    let val = wordx_span::decode_attr_lossy(&attr);
                    match attr.key.as_ref() {
                        "Id" => {
                            existing_ids.insert(val);
                        }
                        "Type" if val == settings_rel_type => has_settings_rel = true,
                        "Target" if val == "settings.xml" || val == "/word/settings.xml" => {
                            has_settings_rel = true;
                        }
                        _ => {}
                    }
                }
            }
            Err(e) => return Err(e.to_string()),
            _ => {}
        }
    }
    if !has_settings_rel {
        let mut n = 1usize;
        while existing_ids.contains(&format!("rId{n}")) {
            n += 1;
        }
        let close_pos = rels_xml.rfind("</Relationships>").ok_or_else(|| {
            "invalid word/_rels/document.xml.rels: missing </Relationships>".to_string()
        })?;
        let mut patches = PatchSet::new();
        patches.insert_at(
            close_pos,
            format!(
                r#"<Relationship Id="rId{n}" Type="{settings_rel_type}" Target="settings.xml"/>"#
            ),
        );
        let updated_rels = patches.apply(&rels_xml).map_err(|e| e.to_string())?;
        pkg.set_part_string(rels_path, &updated_rels);
    } else if !had_rels || expanded {
        pkg.set_part_string(rels_path, &rels_xml);
    }
    Ok(())
}

pub fn apply_footnote_convert(
    pkg: &mut DocxPackage,
    id: Option<u64>,
    all: bool,
    to_raw: &str,
) -> Result<ConvertNotesResult, String> {
    let to_kind = NoteKind::parse(to_raw).map_err(|e| e.to_string())?;
    let from_kind = to_kind.opposite();
    if !pkg.has_part(from_kind.part_path()) {
        return Err(format!("document has no {}", from_kind.part_path()));
    }
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let source_notes_xml = pkg
        .read_part_string(from_kind.part_path())
        .map_err(|e| e.to_string())?;
    let dest_notes_xml = if pkg.has_part(to_kind.part_path()) {
        Some(
            pkg.read_part_string(to_kind.part_path())
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let res = convert_note(
        &doc_xml,
        &source_notes_xml,
        dest_notes_xml.as_deref(),
        to_kind,
        id,
        all,
    )
    .map_err(|e| e.to_string())?;

    let converted_new_ids: Vec<u64> = res.converted.iter().map(|m| m.new_id).collect();
    let final_dest_notes_xml = migrate_note_rels_on_convert(
        pkg,
        from_kind,
        to_kind,
        &res.updated_source_notes_xml,
        &res.updated_dest_notes_xml,
        &converted_new_ids,
    )?
    .unwrap_or_else(|| res.updated_dest_notes_xml.clone());

    pkg.set_part_string("word/document.xml", &res.updated_doc_xml);
    pkg.set_part_string(from_kind.part_path(), &res.updated_source_notes_xml);
    pkg.set_part_string(to_kind.part_path(), &final_dest_notes_xml);

    if let Some((ct, ct_expanded)) = ensure_content_types_xml(pkg)? {
        let (ct2, changed) =
            ensure_notes_in_content_types(&ct, to_kind).map_err(|e| e.to_string())?;
        if changed || ct_expanded {
            pkg.set_part_string("[Content_Types].xml", &ct2);
        }
    }
    let had_doc_rels = pkg.has_part("word/_rels/document.xml.rels");
    let (rels, rels_expanded) = ensure_doc_rels_xml(pkg)?;
    let (rels2, changed) = ensure_notes_in_rels(&rels, to_kind).map_err(|e| e.to_string())?;
    if !had_doc_rels || rels_expanded || changed {
        pkg.set_part_string("word/_rels/document.xml.rels", &rels2);
    }

    Ok(res)
}

#[derive(Debug, Serialize)]
pub struct NoteConvertCliReport {
    pub from_kind: NoteKind,
    pub to_kind: NoteKind,
    pub converted: Vec<wordx_review::ConvertedNoteMapping>,
    pub dry_run: bool,
    pub destination: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_footnote_convert(
    input: &Path,
    output: Option<&Path>,
    id: Option<u64>,
    all: bool,
    to_raw: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_footnote_convert(&mut pkg, id, all, to_raw)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let out_rep = NoteConvertCliReport {
        from_kind: res.from_kind,
        to_kind: res.to_kind,
        converted: res.converted,
        dry_run: save_rep.is_none(),
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };

    if json_out {
        emit_write_json(&out_rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Converted {} {:?}(s) -> {:?}{}",
            out_rep.converted.len(),
            out_rep.from_kind,
            out_rep.to_kind,
            out_rep
                .destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn apply_footnote_props(
    pkg: &mut DocxPackage,
    kind_raw: &str,
    section_idx: Option<usize>,
    restart_raw: Option<&str>,
    num_fmt_raw: Option<&str>,
    num_start: Option<u32>,
) -> Result<SetNotePropsResult, String> {
    let kind = NoteKind::parse(kind_raw).map_err(|e| e.to_string())?;
    let restart = restart_raw
        .map(NoteRestart::parse)
        .transpose()
        .map_err(|e| e.to_string())?;
    let num_fmt = num_fmt_raw
        .map(NoteNumberFormat::parse)
        .transpose()
        .map_err(|e| e.to_string())?;

    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let settings_xml = if pkg.has_part("word/settings.xml") {
        Some(
            pkg.read_part_string("word/settings.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let spec = NotePropsSpec {
        kind,
        section_idx,
        restart,
        num_fmt,
        num_start,
    };
    let res =
        set_note_props(&doc_xml, settings_xml.as_deref(), &spec).map_err(|e| e.to_string())?;

    if let Some(ref updated_doc) = res.updated_doc_xml {
        pkg.set_part_string("word/document.xml", updated_doc);
    }
    if let Some(ref updated_settings) = res.updated_settings_xml {
        let missing = !pkg.has_part("word/settings.xml");
        pkg.set_part_string("word/settings.xml", updated_settings);
        if missing {
            ensure_settings_part_registered(pkg)?;
        }
    }
    Ok(res)
}

#[derive(Debug, Serialize)]
pub struct NotePropsCliReport {
    pub kind: NoteKind,
    pub section_idx: Option<usize>,
    pub target: String,
    pub restart: Option<NoteRestart>,
    pub num_fmt: Option<NoteNumberFormat>,
    pub num_start: Option<u32>,
    pub dry_run: bool,
    pub destination: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_footnote_props(
    input: &Path,
    output: Option<&Path>,
    kind_raw: &str,
    section_idx: Option<usize>,
    restart_raw: Option<&str>,
    num_fmt_raw: Option<&str>,
    num_start: Option<u32>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_footnote_props(
        &mut pkg,
        kind_raw,
        section_idx,
        restart_raw,
        num_fmt_raw,
        num_start,
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let out_rep = NotePropsCliReport {
        kind: res.kind,
        section_idx: res.section_idx,
        target: res.target,
        restart: res.restart,
        num_fmt: res.num_fmt,
        num_start: res.num_start,
        dry_run: save_rep.is_none(),
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };

    if json_out {
        emit_write_json(&out_rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Updated {:?} props on {}{}",
            out_rep.kind,
            out_rep.target,
            out_rep
                .destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn cmd_link_list(path: &Path, part: Option<&str>, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let part_path = resolve_part_path(part);
    let rels_path = rels_part_for_source(&part_path);
    let doc_xml = pkg
        .read_part_string(&part_path)
        .map_err(|e| e.to_string())?;
    let rels_xml = if pkg.has_part(&rels_path) {
        pkg.read_part_string(&rels_path)
            .map_err(|e| e.to_string())?
    } else {
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#.to_string()
    };
    let items = list_hyperlinks(&doc_xml, &rels_xml).map_err(|e| e.to_string())?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&items).map_err(|e| e.to_string())?
        );
    } else if items.is_empty() {
        println!("No hyperlinks found.");
    } else {
        for h in items {
            let loc = h
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            let target = h
                .url
                .as_deref()
                .or(h.anchor.as_deref())
                .unwrap_or("<missing>");
            let broken_tag = if h.broken { " [BROKEN]" } else { "" };
            println!(
                "[#{} | {} | rid={}{} ] \"{}\" -> {}",
                h.index,
                loc,
                escape_terminal_text(h.r_id.as_deref().unwrap_or("-")),
                broken_tag,
                escape_terminal_text(&h.text),
                escape_terminal_text(target)
            );
        }
    }
    Ok(())
}

pub fn apply_link_add(
    pkg: &mut DocxPackage,
    para: Option<&str>,
    anchor: Option<&str>,
    target_text: &str,
    url: &str,
) -> Result<AddHyperlinkResult, String> {
    let selector = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let rels_xml = if pkg.has_part("word/_rels/document.xml.rels") {
        pkg.read_part_string("word/_rels/document.xml.rels")
            .map_err(|e| e.to_string())?
    } else {
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#.to_string()
    };

    let res = add_hyperlink(&doc_xml, &rels_xml, &selector, target_text, url)
        .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &res.updated_doc_xml);
    pkg.set_part_string("word/_rels/document.xml.rels", &res.updated_rels_xml);
    Ok(res)
}

#[derive(Debug, Serialize)]
pub struct LinkAddCliReport {
    pub r_id: String,
    pub url: String,
    pub para_idx: usize,
    pub target_text: String,
    pub dry_run: bool,
    pub destination: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_link_add(
    input: &Path,
    output: Option<&Path>,
    para: Option<&str>,
    anchor: Option<&str>,
    target_text: &str,
    url: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_link_add(&mut pkg, para, anchor, target_text, url)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let out_rep = LinkAddCliReport {
        r_id: res.r_id,
        url: res.url,
        para_idx: res.para_idx,
        target_text: res.target_text,
        dry_run: save_rep.is_none(),
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };

    if json_out {
        emit_write_json(&out_rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Linked \"{}\" in p{} -> {} ({}){}",
            out_rep.target_text,
            out_rep.para_idx,
            out_rep.url,
            out_rep.r_id,
            out_rep
                .destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct LinkUpdateApplyResult {
    pub part: String,
    pub rels_part: String,
    pub result: UpdateHyperlinkResult,
}

#[allow(clippy::too_many_arguments)]
pub fn apply_link_update(
    pkg: &mut DocxPackage,
    old_url: Option<&str>,
    r_id: Option<&str>,
    new_url: &str,
    update_text: bool,
    new_text: Option<&str>,
    part: Option<&str>,
) -> Result<LinkUpdateApplyResult, String> {
    let part_path = resolve_part_path(part);
    let rels_path = rels_part_for_source(&part_path);
    let doc_xml = pkg
        .read_part_string(&part_path)
        .map_err(|e| e.to_string())?;
    let rels_xml = if pkg.has_part(&rels_path) {
        pkg.read_part_string(&rels_path)
            .map_err(|e| e.to_string())?
    } else {
        return Err(format!(
            "relationship part '{rels_path}' not found for '{part_path}'"
        ));
    };

    let res = update_hyperlink(
        &doc_xml,
        &rels_xml,
        &UpdateHyperlinkOptions {
            old_url,
            r_id,
            new_url,
            update_text,
            new_text,
        },
    )
    .map_err(|e| e.to_string())?;

    if res.updated_doc_xml != doc_xml {
        pkg.set_part_string(&part_path, &res.updated_doc_xml);
    }
    if res.updated_rels_xml != rels_xml {
        pkg.set_part_string(&rels_path, &res.updated_rels_xml);
    }

    Ok(LinkUpdateApplyResult {
        part: part_path,
        rels_part: rels_path,
        result: res,
    })
}

#[derive(Debug, Serialize)]
pub struct LinkUpdateCliReport {
    pub part: String,
    pub rels_part: String,
    pub matched_r_ids: Vec<String>,
    pub old_urls: Vec<String>,
    pub new_url: String,
    pub rels_updated: usize,
    pub hyperlinks_matched: usize,
    pub text_updated: usize,
    pub dry_run: bool,
    pub destination: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_link_update(
    input: &Path,
    output: Option<&Path>,
    old_url: Option<&str>,
    r_id: Option<&str>,
    new_url: &str,
    update_text: bool,
    new_text: Option<&str>,
    part: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let applied = apply_link_update(
        &mut pkg,
        old_url,
        r_id,
        new_url,
        update_text,
        new_text,
        part,
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let out_rep = LinkUpdateCliReport {
        part: applied.part,
        rels_part: applied.rels_part,
        matched_r_ids: applied.result.matched_r_ids,
        old_urls: applied.result.old_urls,
        new_url: applied.result.new_url,
        rels_updated: applied.result.rels_updated,
        hyperlinks_matched: applied.result.hyperlinks_matched,
        text_updated: applied.result.text_updated,
        dry_run: save_rep.is_none(),
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };

    if json_out {
        emit_write_json(&out_rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Updated {} relationship(s) [{}] -> {} in {} ({} hyperlink(s) matched, {} display text(s) updated){}",
            out_rep.rels_updated,
            escape_terminal_text(&out_rep.matched_r_ids.join(", ")),
            escape_terminal_text(&out_rep.new_url),
            escape_terminal_text(&out_rep.part),
            out_rep.hyperlinks_matched,
            out_rep.text_updated,
            out_rep
                .destination
                .as_deref()
                .map(|d| format!(" -> {}", escape_terminal_text(d)))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct LinkCheckReport {
    pub ok: bool,
    pub total: usize,
    pub broken_count: usize,
    pub broken: Vec<wordx_review::BrokenHyperlink>,
}

fn link_check_parts_for_arg(pkg: &DocxPackage, part: Option<&str>) -> Vec<String> {
    if part
        .map(str::trim)
        .is_some_and(|p| p.eq_ignore_ascii_case("all") || p == "*")
    {
        let mut parts: Vec<String> = pkg
            .part_names()
            .into_iter()
            .filter(|p| {
                matches!(
                    p.as_str(),
                    "word/document.xml"
                        | "word/footnotes.xml"
                        | "word/endnotes.xml"
                        | "word/comments.xml"
                ) || ((p.starts_with("word/header") || p.starts_with("word/footer"))
                    && p.ends_with(".xml"))
            })
            .collect();
        parts.sort_by(|a, b| natural_part_sort_key(a).cmp(&natural_part_sort_key(b)));
        if parts.is_empty() {
            parts.push("word/document.xml".to_string());
        }
        parts
    } else {
        vec![resolve_part_path(part)]
    }
}

pub fn build_link_check_report_for_part(
    path: &Path,
    part: Option<&str>,
) -> Result<LinkCheckReport, String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let parts = link_check_parts_for_arg(&pkg, part);
    let mut total = 0usize;
    let mut broken = Vec::new();
    for part_path in parts {
        let rels_path = rels_part_for_source(&part_path);
        let doc_xml = pkg
            .read_part_string(&part_path)
            .map_err(|e| e.to_string())?;
        let rels_xml = if pkg.has_part(&rels_path) {
            pkg.read_part_string(&rels_path)
                .map_err(|e| e.to_string())?
        } else {
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#.to_string()
        };
        let all = list_hyperlinks(&doc_xml, &rels_xml).map_err(|e| e.to_string())?;
        total += all.len();
        for item in all.into_iter().filter(|item| item.broken) {
            let (r_id, reason) = match item.r_id {
                Some(ref rid) if rid.trim().is_empty() => (
                    rid.clone(),
                    "empty r:id attribute on <w:hyperlink>".to_string(),
                ),
                Some(ref rid) => {
                    let reason = if let Some(ref url) = item.url {
                        if url.trim().is_empty() {
                            format!("relationship '{rid}' has an empty Target")
                        } else {
                            format!(
                                "relationship '{rid}' does not have hyperlink relationship Type"
                            )
                        }
                    } else {
                        format!("relationship '{rid}' missing from {rels_path}")
                    };
                    (rid.clone(), reason)
                }
                None => {
                    let reason = if item.anchor.is_some() {
                        "empty w:anchor attribute on <w:hyperlink>".to_string()
                    } else {
                        "missing both r:id and non-empty w:anchor on <w:hyperlink>".to_string()
                    };
                    (String::new(), reason)
                }
            };
            broken.push(BrokenHyperlink {
                index: item.index,
                r_id,
                text: item.text,
                para_idx: item.para_idx,
                reason,
            });
        }
    }
    Ok(LinkCheckReport {
        ok: broken.is_empty(),
        total,
        broken_count: broken.len(),
        broken,
    })
}

pub fn cmd_link_check(path: &Path, part: Option<&str>, json_out: bool) -> Result<(), String> {
    let rep = build_link_check_report_for_part(path, part)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else if rep.ok {
        println!("[OK] All {} hyperlink(s) valid.", rep.total);
    } else {
        eprintln!(
            "[FAILED] Found {} broken hyperlink(s) out of {}:",
            rep.broken_count, rep.total
        );
        for b in &rep.broken {
            let loc = b
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            eprintln!(
                "  - #{} ({loc}, rId='{}', text='{}'): {}",
                b.index,
                escape_terminal_text(&b.r_id),
                escape_terminal_text(&b.text),
                escape_terminal_text(&b.reason)
            );
        }
    }
    if rep.ok {
        Ok(())
    } else {
        Err(format!("{} broken hyperlink(s) detected", rep.broken_count))
    }
}

pub fn inspect_package_metadata(pkg: &DocxPackage) -> Result<MetadataReport, String> {
    let batch = pkg
        .read_parts_batch_strings(&["docProps/core.xml", "docProps/app.xml"])
        .map_err(|e| e.to_string())?;
    inspect_metadata(
        batch.get("docProps/core.xml").map(String::as_str),
        batch.get("docProps/app.xml").map(String::as_str),
    )
    .map_err(|e| e.to_string())
}

fn author_xml_parts(pkg: &DocxPackage) -> Vec<String> {
    pkg.part_names()
        .into_iter()
        .filter(|p| {
            matches!(
                p.as_str(),
                "word/document.xml"
                    | "word/comments.xml"
                    | "word/footnotes.xml"
                    | "word/endnotes.xml"
                    | "word/people.xml"
            ) || ((p.starts_with("word/header") || p.starts_with("word/footer"))
                && p.ends_with(".xml"))
        })
        .collect()
}

fn rsid_xml_parts(pkg: &DocxPackage) -> Vec<String> {
    pkg.part_names()
        .into_iter()
        .filter(|p| {
            matches!(
                p.as_str(),
                "word/document.xml"
                    | "word/settings.xml"
                    | "word/styles.xml"
                    | "word/footnotes.xml"
                    | "word/endnotes.xml"
            ) || ((p.starts_with("word/header") || p.starts_with("word/footer"))
                && p.ends_with(".xml"))
        })
        .collect()
}

pub fn collect_docpr_candidate_parts(pkg: &DocxPackage) -> Result<Vec<(String, String)>, String> {
    let targets: Vec<String> = pkg
        .part_names()
        .into_iter()
        .filter(|part| {
            part == "word/document.xml"
                || ((part.starts_with("word/header") || part.starts_with("word/footer"))
                    && part.ends_with(".xml"))
                || matches!(
                    part.as_str(),
                    "word/footnotes.xml" | "word/endnotes.xml" | "word/comments.xml"
                )
        })
        .collect();
    let refs: Vec<&str> = targets.iter().map(String::as_str).collect();
    let batch = pkg
        .read_parts_batch_strings(&refs)
        .map_err(|e| e.to_string())?;
    Ok(batch.into_iter().collect())
}

pub fn audit_package_media(pkg: &DocxPackage) -> Result<MediaAuditReport, String> {
    let part_names = pkg.part_names();
    let media_parts: Vec<(String, u64)> = if part_names.iter().any(|p| p.starts_with("word/media/"))
    {
        pkg.part_sizes()
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|(name, _)| name.starts_with("word/media/") && !name.ends_with('/'))
            .collect()
    } else {
        Vec::new()
    };

    let targets: Vec<&str> = part_names
        .iter()
        .filter(|name| {
            name.ends_with(".rels") || (name.ends_with(".xml") && *name != "[Content_Types].xml")
        })
        .map(String::as_str)
        .collect();
    let batch = pkg
        .read_parts_batch_strings(&targets)
        .map_err(|e| e.to_string())?;

    let mut xml_refs: Vec<(&str, &str)> = Vec::new();
    let mut rels_refs: Vec<(&str, &str)> = Vec::new();
    for (name, xml) in &batch {
        if name.ends_with(".rels") {
            rels_refs.push((name.as_str(), xml.as_str()));
        } else {
            xml_refs.push((name.as_str(), xml.as_str()));
        }
    }

    audit_media_references(&media_parts, &xml_refs, &rels_refs).map_err(|e| e.to_string())
}

fn hidden_text_xml_parts(pkg: &DocxPackage) -> Vec<String> {
    pkg.part_names()
        .into_iter()
        .filter(|p| {
            matches!(
                p.as_str(),
                "word/document.xml" | "word/footnotes.xml" | "word/endnotes.xml"
            ) || ((p.starts_with("word/header") || p.starts_with("word/footer"))
                && p.ends_with(".xml"))
        })
        .collect()
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SanitizeSecurityOptions {
    pub strip_macros: bool,
    pub strip_external_templates: bool,
    pub strip_tracking_links: bool,
    pub strip_hidden_text: bool,
    pub clear_update_fields: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SanitizeOptions<'a> {
    pub anonymize_authors: Option<&'a str>,
    pub strip_rsids: bool,
    pub prune_unused_media: bool,
    pub fix_docpr_ids: bool,
    pub security: SanitizeSecurityOptions,
    /// Metadata scrubbing policy:
    /// - `None` (default): scrub `core.xml`/`app.xml` unless only structural maintenance flags
    ///   (`prune_unused_media`, `fix_docpr_ids`, `clear_update_fields`) are set.
    /// - `Some(true)`: always scrub `core.xml`/`app.xml`.
    /// - `Some(false)`: always preserve `core.xml`/`app.xml`.
    pub strip_metadata: Option<bool>,
}

fn count_truthy_dirty_attrs(xml: &str) -> usize {
    let mut reader = quick_xml::Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut count = 0usize;
    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Eof) | Err(_) => break,
            Ok(quick_xml::events::Event::Start(ref e))
            | Ok(quick_xml::events::Event::Empty(ref e))
                if matches!(e.name().as_ref(), "w:fldChar" | "w:fldSimple")
                    && e.attributes().flatten().any(|a| {
                        a.key.as_ref() == "w:dirty" && {
                            let owned = wordx_span::decode_attr_lossy(&a);
                            let v = owned.trim();
                            v.eq_ignore_ascii_case("true") || v == "1"
                        }
                    }) =>
            {
                count += 1;
            }
            _ => {}
        }
    }
    count
}

#[derive(Debug, Serialize)]
pub struct SanitizeInspectReport {
    #[serde(flatten)]
    pub metadata: MetadataReport,
    pub security: SecurityAuditReport,
}

pub fn audit_package_security_in_pkg(pkg: &DocxPackage) -> Result<SecurityAuditReport, String> {
    let part_names = pkg.part_names();
    let targets: Vec<&str> = part_names
        .iter()
        .filter(|name| name.ends_with(".rels") || name.ends_with(".xml"))
        .map(String::as_str)
        .collect();
    let batch = pkg
        .read_parts_batch_strings(&targets)
        .map_err(|e| e.to_string())?;

    let mut xml_refs: Vec<(&str, &str)> = Vec::new();
    let mut rels_refs: Vec<(&str, &str)> = Vec::new();
    for (name, xml) in &batch {
        if name.ends_with(".rels") {
            rels_refs.push((name.as_str(), xml.as_str()));
        } else {
            xml_refs.push((name.as_str(), xml.as_str()));
        }
    }

    audit_package_security(&part_names, &xml_refs, &rels_refs).map_err(|e| e.to_string())
}

pub fn inspect_package_security_and_metadata(
    pkg: &DocxPackage,
) -> Result<SanitizeInspectReport, String> {
    let metadata = inspect_package_metadata(pkg)?;
    let security = audit_package_security_in_pkg(pkg)?;
    Ok(SanitizeInspectReport { metadata, security })
}

pub fn apply_sanitize(
    pkg: &mut DocxPackage,
    anonymize_authors: Option<&str>,
    strip_rsids: bool,
) -> Result<SanitizeReport, String> {
    apply_sanitize_with_opts(pkg, anonymize_authors, strip_rsids, false, false)
}

pub fn apply_sanitize_with_opts(
    pkg: &mut DocxPackage,
    anonymize_authors: Option<&str>,
    strip_rsids: bool,
    prune_unused_media: bool,
    fix_docpr_ids: bool,
) -> Result<SanitizeReport, String> {
    apply_sanitize_with_security(
        pkg,
        anonymize_authors,
        strip_rsids,
        prune_unused_media,
        fix_docpr_ids,
        SanitizeSecurityOptions::default(),
    )
}

pub fn apply_sanitize_with_security(
    pkg: &mut DocxPackage,
    anonymize_authors: Option<&str>,
    strip_rsids: bool,
    prune_unused_media: bool,
    fix_docpr_ids: bool,
    security: SanitizeSecurityOptions,
) -> Result<SanitizeReport, String> {
    apply_sanitize_with_options(
        pkg,
        SanitizeOptions {
            anonymize_authors,
            strip_rsids,
            prune_unused_media,
            fix_docpr_ids,
            security,
            strip_metadata: None,
        },
    )
}

pub fn apply_sanitize_with_options(
    pkg: &mut DocxPackage,
    opts: SanitizeOptions<'_>,
) -> Result<SanitizeReport, String> {
    let SanitizeOptions {
        anonymize_authors,
        strip_rsids,
        prune_unused_media,
        fix_docpr_ids,
        security,
        strip_metadata,
    } = opts;
    let has_maintenance_flags = prune_unused_media || fix_docpr_ids || security.clear_update_fields;
    let has_privacy_flags = anonymize_authors.is_some()
        || strip_rsids
        || security.strip_macros
        || security.strip_external_templates
        || security.strip_tracking_links
        || security.strip_hidden_text;
    let maintenance_only = has_maintenance_flags && !has_privacy_flags;
    let should_strip_metadata = strip_metadata.unwrap_or(!maintenance_only);

    let mut rep = SanitizeReport::default();

    if should_strip_metadata && pkg.has_part("docProps/core.xml") {
        let core_xml = pkg
            .read_part_string("docProps/core.xml")
            .map_err(|e| e.to_string())?;
        let (updated, cleared) = sanitize_core_xml(&core_xml).map_err(|e| e.to_string())?;
        if !cleared.is_empty() {
            pkg.set_part_string("docProps/core.xml", &updated);
            rep.core_fields_cleared = cleared;
        }
    }

    if should_strip_metadata && pkg.has_part("docProps/app.xml") {
        let app_xml = pkg
            .read_part_string("docProps/app.xml")
            .map_err(|e| e.to_string())?;
        let (updated, cleared) = sanitize_app_xml(&app_xml).map_err(|e| e.to_string())?;
        if !cleared.is_empty() {
            pkg.set_part_string("docProps/app.xml", &updated);
            rep.app_fields_cleared = cleared;
        }
    }

    if let Some(replacement) = anonymize_authors {
        for part in author_xml_parts(pkg) {
            let xml = pkg.read_part_string(&part).map_err(|e| e.to_string())?;
            let (updated, cnt) =
                anonymize_authors_in_xml(&xml, replacement).map_err(|e| e.to_string())?;
            if cnt > 0 {
                pkg.set_part_string(&part, &updated);
                rep.authors_anonymized += cnt;
            }
        }
    }

    if strip_rsids {
        for part in rsid_xml_parts(pkg) {
            let xml = pkg.read_part_string(&part).map_err(|e| e.to_string())?;
            let (updated, cnt) = strip_rsids_in_xml(&xml).map_err(|e| e.to_string())?;
            if cnt > 0 {
                pkg.set_part_string(&part, &updated);
                rep.rsids_removed += cnt;
            }
        }
    }

    if security.strip_hidden_text {
        for part in hidden_text_xml_parts(pkg) {
            let xml = pkg.read_part_string(&part).map_err(|e| e.to_string())?;
            let (updated, cnt) = strip_hidden_text_in_xml(&xml).map_err(|e| e.to_string())?;
            if cnt > 0 {
                pkg.set_part_string(&part, &updated);
                rep.hidden_runs_stripped += cnt;
            }
        }
    }

    if prune_unused_media {
        let audit = audit_package_media(pkg)?;
        for unused_part in &audit.unused_media_parts {
            pkg.remove_part(unused_part);
        }
        rep.pruned_media_parts = audit.unused_media_parts.clone();
        rep.pruned_media_bytes = audit.unused_media_bytes;

        let mut orphan_by_rels: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (rels_part, rel_id, _) in audit.orphaned_media_rels {
            orphan_by_rels.entry(rels_part).or_default().insert(rel_id);
        }
        for (rels_part, orphan_ids) in orphan_by_rels {
            let rels_xml = pkg
                .read_part_string(&rels_part)
                .map_err(|e| e.to_string())?;
            let (updated_rels, removed) = prune_unused_media_rels_in_xml(&rels_xml, &orphan_ids)
                .map_err(|e| e.to_string())?;
            if removed > 0 {
                pkg.set_part_string(&rels_part, &updated_rels);
                rep.pruned_rels += removed;
            }
        }

        if !rep.pruned_media_parts.is_empty() && pkg.has_part("[Content_Types].xml") {
            let removed_set: BTreeSet<String> = rep.pruned_media_parts.iter().cloned().collect();
            let ct_xml = pkg
                .read_part_string("[Content_Types].xml")
                .map_err(|e| e.to_string())?;
            let (updated_ct, removed_ct) =
                prune_content_type_overrides_for_parts(&ct_xml, &removed_set)
                    .map_err(|e| e.to_string())?;
            if removed_ct > 0 {
                pkg.set_part_string("[Content_Types].xml", &updated_ct);
            }
        }
    }

    if fix_docpr_ids {
        let owned = collect_docpr_candidate_parts(pkg)?;
        let part_refs: Vec<(&str, &str)> = owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let fixed = fix_duplicate_docpr_ids_in_parts(&part_refs).map_err(|e| e.to_string())?;
        for (part_name, updated_xml) in fixed.updated_parts {
            pkg.set_part_string(&part_name, &updated_xml);
        }
        rep.docpr_ids_reassigned = fixed.reassigned_count;
    }

    if security.strip_macros {
        let all_parts = pkg.part_names();
        let macro_parts: Vec<String> = all_parts
            .iter()
            .filter(|name| is_macro_or_activex_part(name))
            .cloned()
            .collect();
        for part in &macro_parts {
            pkg.remove_part(part);
        }
        for part in &all_parts {
            let lower = part.to_ascii_lowercase();
            if part.ends_with('/') && (lower.starts_with("activex/") || lower.contains("/activex/"))
            {
                pkg.remove_part(part);
            }
        }
        rep.macros_stripped = macro_parts;

        if pkg.has_part("[Content_Types].xml") {
            let mut ct_xml = pkg
                .read_part_string("[Content_Types].xml")
                .map_err(|e| e.to_string())?;
            let mut ct_changed = false;
            if !rep.macros_stripped.is_empty() {
                let removed_set: BTreeSet<String> = rep.macros_stripped.iter().cloned().collect();
                let (pruned_ct, cnt) =
                    prune_content_type_overrides_for_parts(&ct_xml, &removed_set)
                        .map_err(|e| e.to_string())?;
                if cnt > 0 {
                    ct_xml = pruned_ct;
                    ct_changed = true;
                }
            }
            let (norm_ct, norm_cnt) =
                normalize_macro_enabled_content_types(&ct_xml).map_err(|e| e.to_string())?;
            if norm_cnt > 0 {
                ct_xml = norm_ct;
                ct_changed = true;
            }
            if ct_changed {
                pkg.set_part_string("[Content_Types].xml", &ct_xml);
            }
        }
    }

    if security.strip_external_templates && pkg.has_part("word/settings.xml") {
        let settings_xml = pkg
            .read_part_string("word/settings.xml")
            .map_err(|e| e.to_string())?;
        let (updated, removed) =
            strip_external_template_in_settings(&settings_xml).map_err(|e| e.to_string())?;
        if removed > 0 {
            pkg.set_part_string("word/settings.xml", &updated);
            rep.external_templates_stripped += removed;
        }
    }

    if security.strip_macros || security.strip_external_templates || security.strip_tracking_links {
        let mut tracking_by_owner: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut hyperlinks_by_owner: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut controls_by_owner: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for rels_part in pkg
            .part_names()
            .into_iter()
            .filter(|p| p.ends_with(".rels"))
        {
            let owner_part = source_part_for_rels(&rels_part).unwrap_or_default();
            let rels_xml = pkg
                .read_part_string(&rels_part)
                .map_err(|e| e.to_string())?;
            let res = strip_security_rels_in_xml(
                &rels_xml,
                &owner_part,
                security.strip_macros,
                security.strip_external_templates,
                security.strip_tracking_links,
            )
            .map_err(|e| e.to_string())?;
            let total_rel_removed = res.removed_template_rels
                + res.removed_tracking_rels
                + res.removed_dangerous_rels
                + res.removed_macro_rels;
            if total_rel_removed > 0 {
                pkg.set_part_string(&rels_part, &res.updated_xml);
                rep.external_templates_stripped += res.removed_template_rels;
                rep.tracking_links_stripped += res.removed_tracking_rels;
                rep.dangerous_rels_stripped += res.removed_dangerous_rels;
                rep.pruned_rels += total_rel_removed;

                if !res.removed_tracking_rids.is_empty() {
                    tracking_by_owner
                        .entry(owner_part.clone())
                        .or_default()
                        .extend(res.removed_tracking_rids);
                }
                if !res.removed_hyperlink_rids.is_empty() {
                    hyperlinks_by_owner
                        .entry(owner_part.clone())
                        .or_default()
                        .extend(res.removed_hyperlink_rids);
                }
                if !res.removed_control_rids.is_empty() {
                    controls_by_owner
                        .entry(owner_part)
                        .or_default()
                        .extend(res.removed_control_rids);
                }
            }
        }

        let candidate_xml_parts = collect_docpr_candidate_parts(pkg)?;
        for (part_name, xml) in candidate_xml_parts {
            let track_rids = tracking_by_owner
                .get(&part_name)
                .cloned()
                .unwrap_or_default();
            let link_rids = hyperlinks_by_owner
                .get(&part_name)
                .cloned()
                .unwrap_or_default();
            let ctrl_rids = controls_by_owner
                .get(&part_name)
                .cloned()
                .unwrap_or_default();
            if security.strip_tracking_links
                || !track_rids.is_empty()
                || !link_rids.is_empty()
                || !ctrl_rids.is_empty()
            {
                let extra_untracked_r_links = if security.strip_tracking_links {
                    count_untracked_r_link_refs(&xml, &track_rids)
                } else {
                    0
                };
                let (updated_xml, track_refs, other_refs) = strip_security_refs_in_xml(
                    &xml,
                    &track_rids,
                    &link_rids,
                    &ctrl_rids,
                    security.strip_tracking_links,
                )
                .map_err(|e| e.to_string())?;
                if track_refs > 0 || other_refs > 0 {
                    pkg.set_part_string(&part_name, &updated_xml);
                    rep.tracking_links_stripped += extra_untracked_r_links;
                }
            }
        }
    }

    if security.clear_update_fields {
        if pkg.has_part("word/settings.xml") {
            let settings_xml = pkg
                .read_part_string("word/settings.xml")
                .map_err(|e| e.to_string())?;
            if let Some(updated_settings) =
                remove_update_fields(&settings_xml).map_err(|e| e.to_string())?
            {
                pkg.set_part_string("word/settings.xml", &updated_settings);
                rep.update_fields_cleared = true;
            }
        }
        for part in hidden_text_xml_parts(pkg) {
            let xml = pkg.read_part_string(&part).map_err(|e| e.to_string())?;
            if let Some(updated_xml) = strip_dirty_field_attrs(&xml).map_err(|e| e.to_string())? {
                let removed = count_truthy_dirty_attrs(&xml)
                    .saturating_sub(count_truthy_dirty_attrs(&updated_xml))
                    .max(1);
                pkg.set_part_string(&part, &updated_xml);
                rep.dirty_fields_cleared += removed;
            }
        }
    }

    Ok(rep)
}

#[derive(Debug, Serialize)]
pub struct SanitizeCliReport {
    pub core_fields_cleared: Vec<String>,
    pub app_fields_cleared: Vec<String>,
    pub authors_anonymized: usize,
    pub rsids_removed: usize,
    pub pruned_media_parts: Vec<String>,
    pub pruned_media_bytes: u64,
    pub pruned_rels: usize,
    pub docpr_ids_reassigned: usize,
    pub macros_stripped: Vec<String>,
    pub external_templates_stripped: usize,
    pub tracking_links_stripped: usize,
    pub dangerous_rels_stripped: usize,
    pub hidden_runs_stripped: usize,
    pub update_fields_cleared: bool,
    pub dirty_fields_cleared: usize,
    pub dry_run: bool,
    pub destination: Option<String>,
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn cmd_sanitize(
    input: &Path,
    output: Option<&Path>,
    inspect_only: bool,
    anonymize_authors: Option<&str>,
    strip_rsids: bool,
    prune_unused_media: bool,
    fix_docpr_ids: bool,
    strip_macros: bool,
    strip_external_templates: bool,
    strip_tracking_links: bool,
    strip_hidden_text: bool,
    clear_update_fields: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    cmd_sanitize_with_options(
        input,
        output,
        inspect_only,
        SanitizeOptions {
            anonymize_authors,
            strip_rsids,
            prune_unused_media,
            fix_docpr_ids,
            security: SanitizeSecurityOptions {
                strip_macros,
                strip_external_templates,
                strip_tracking_links,
                strip_hidden_text,
                clear_update_fields,
            },
            strip_metadata: None,
        },
        commit,
        json_out,
    )
}

pub fn cmd_sanitize_with_options(
    input: &Path,
    output: Option<&Path>,
    inspect_only: bool,
    opts: SanitizeOptions<'_>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    if inspect_only {
        let pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
        let rep = inspect_package_security_and_metadata(&pkg)?;
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
            );
        } else {
            println!(
                "Metadata (has_identifying_metadata={}): creator={:?}, last_modified_by={:?}, company={:?}, manager={:?}, template={:?}, keywords={:?}",
                rep.metadata.has_identifying_metadata,
                rep.metadata.creator.as_deref().map(escape_terminal_text),
                rep.metadata
                    .last_modified_by
                    .as_deref()
                    .map(escape_terminal_text),
                rep.metadata.company.as_deref().map(escape_terminal_text),
                rep.metadata.manager.as_deref().map(escape_terminal_text),
                rep.metadata.template.as_deref().map(escape_terminal_text),
                rep.metadata.keywords.as_deref().map(escape_terminal_text)
            );
            println!(
                "Security (clean={}): dangerous_rel_uris={}, external_templates={}, external_tracking_links={}, macro_or_activex_parts={}, ole_embeddings={}",
                rep.security.is_clean,
                rep.security.dangerous_rel_uris,
                rep.security.external_templates,
                rep.security.external_tracking_links,
                rep.security.macro_or_activex_parts,
                rep.security.ole_embeddings,
            );
            for f in &rep.security.findings {
                println!(
                    "  - [{:?}] {}: {}",
                    f.kind,
                    escape_terminal_text(&f.part),
                    escape_terminal_text(&f.detail)
                );
            }
        }
        return Ok(());
    }

    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_sanitize_with_options(&mut pkg, opts)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let out_rep = SanitizeCliReport {
        core_fields_cleared: rep.core_fields_cleared,
        app_fields_cleared: rep.app_fields_cleared,
        authors_anonymized: rep.authors_anonymized,
        rsids_removed: rep.rsids_removed,
        pruned_media_parts: rep.pruned_media_parts,
        pruned_media_bytes: rep.pruned_media_bytes,
        pruned_rels: rep.pruned_rels,
        docpr_ids_reassigned: rep.docpr_ids_reassigned,
        macros_stripped: rep.macros_stripped,
        external_templates_stripped: rep.external_templates_stripped,
        tracking_links_stripped: rep.tracking_links_stripped,
        dangerous_rels_stripped: rep.dangerous_rels_stripped,
        hidden_runs_stripped: rep.hidden_runs_stripped,
        update_fields_cleared: rep.update_fields_cleared,
        dirty_fields_cleared: rep.dirty_fields_cleared,
        dry_run: save_rep.is_none(),
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };

    if json_out {
        emit_write_json(&out_rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Sanitized package (core_cleared={:?}, app_cleared={:?}, authors_anonymized={}, rsids_removed={}, pruned_media={}, pruned_rels={}, docpr_ids_reassigned={}, macros_stripped={}, templates_stripped={}, tracking_stripped={}, dangerous_rels_stripped={}, hidden_runs_stripped={}, update_fields_cleared={}, dirty_fields_cleared={}){}",
            out_rep.core_fields_cleared,
            out_rep.app_fields_cleared,
            out_rep.authors_anonymized,
            out_rep.rsids_removed,
            out_rep.pruned_media_parts.len(),
            out_rep.pruned_rels,
            out_rep.docpr_ids_reassigned,
            out_rep.macros_stripped.len(),
            out_rep.external_templates_stripped,
            out_rep.tracking_links_stripped,
            out_rep.dangerous_rels_stripped,
            out_rep.hidden_runs_stripped,
            out_rep.update_fields_cleared,
            out_rep.dirty_fields_cleared,
            out_rep
                .destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct ExportPdfReport {
    pub source: String,
    pub pdf_path: String,
}

#[derive(Debug, Serialize)]
pub struct ExportPagesReport {
    pub source: String,
    pub out_dir: String,
    pub dpi: u32,
    pub pages: Vec<String>,
}

pub fn apply_export_pdf(input: &Path, out_pdf: &Path) -> Result<ExportPdfReport, String> {
    let bridge = select_bridge(true);
    bridge
        .export_pdf(input, out_pdf)
        .map_err(|e| e.to_string())?;
    Ok(ExportPdfReport {
        source: input.display().to_string(),
        pdf_path: out_pdf.display().to_string(),
    })
}

pub fn cmd_export_pdf(input: &Path, out_pdf: &Path, json_out: bool) -> Result<(), String> {
    let rep = apply_export_pdf(input, out_pdf)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        println!("[OK] Exported PDF -> {}", rep.pdf_path);
    }
    Ok(())
}

struct TempFileCleanup(Option<PathBuf>);

impl Drop for TempFileCleanup {
    fn drop(&mut self) {
        if let Some(ref p) = self.0 {
            let _ = fs::remove_file(p);
        }
    }
}

pub fn apply_export_pages(
    input: &Path,
    out_dir: &Path,
    dpi: u32,
) -> Result<ExportPagesReport, String> {
    if !input.exists() {
        return Err(format!("input file '{}' does not exist", input.display()));
    }
    let is_pdf = input
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));

    let mut _tmp_guard = TempFileCleanup(None);
    let pdf_path = if is_pdf {
        input.to_path_buf()
    } else {
        static EXPORT_PDF_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = EXPORT_PDF_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp_pdf = std::env::temp_dir().join(format!(
            "wordx-export-{}-{nanos}-{seq}.pdf",
            std::process::id()
        ));
        let bridge = select_bridge(true);
        bridge
            .export_pdf(input, &tmp_pdf)
            .map_err(|e| e.to_string())?;
        _tmp_guard.0 = Some(tmp_pdf.clone());
        tmp_pdf
    };

    let pages = render_pdf_pages(&pdf_path, out_dir, dpi).map_err(|e| e.to_string())?;
    Ok(ExportPagesReport {
        source: input.display().to_string(),
        out_dir: out_dir.display().to_string(),
        dpi,
        pages: pages.into_iter().map(|p| p.display().to_string()).collect(),
    })
}

pub fn cmd_export_pages(
    input: &Path,
    out_dir: &Path,
    dpi: u32,
    json_out: bool,
) -> Result<(), String> {
    let rep = apply_export_pages(input, out_dir, dpi)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "[OK] Rendered {} page(s) at {} DPI -> {}",
            rep.pages.len(),
            rep.dpi,
            rep.out_dir
        );
        for p in &rep.pages {
            println!("  {p}");
        }
    }
    Ok(())
}

#[inline]
fn is_false_flag(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Serialize)]
pub struct ExportMdCliReport {
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extract_media_dir: Option<String>,
    pub view: String,
    pub frontmatter: bool,
    #[serde(default, skip_serializing_if = "is_false_flag")]
    pub include_comments: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    pub media_files_written: usize,
    pub paragraphs_exported: usize,
    pub tables_exported: usize,
    pub headings_exported: usize,
    pub lists_exported: usize,
    pub math_exported: usize,
    pub footnotes_exported: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
}

fn normalize_lexical_components(path: &Path) -> Vec<std::path::Component<'_>> {
    let mut stack: Vec<std::path::Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => match stack.last() {
                Some(std::path::Component::Normal(_)) => {
                    stack.pop();
                }
                Some(std::path::Component::RootDir) | Some(std::path::Component::Prefix(_)) => {}
                _ => stack.push(comp),
            },
            _ => stack.push(comp),
        }
    }
    stack
}

fn components_to_slash_string(comps: &[std::path::Component<'_>]) -> String {
    let mut out = PathBuf::new();
    for c in comps {
        out.push(c.as_os_str());
    }
    out.to_string_lossy().replace('\\', "/")
}

fn compute_media_prefix(output_md: Option<&Path>, extract_dir: &Path) -> String {
    let Some(out_md) = output_md else {
        let comps = normalize_lexical_components(extract_dir);
        let s = components_to_slash_string(&comps);
        return if s.is_empty() { ".".to_string() } else { s };
    };

    let raw_out_dir = out_md
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let cwd = std::env::current_dir().ok();
    let (out_buf, ext_buf) = if raw_out_dir.is_absolute() != extract_dir.is_absolute() {
        if let Some(ref cwd) = cwd {
            (
                if raw_out_dir.is_absolute() {
                    raw_out_dir.to_path_buf()
                } else {
                    cwd.join(raw_out_dir)
                },
                if extract_dir.is_absolute() {
                    extract_dir.to_path_buf()
                } else {
                    cwd.join(extract_dir)
                },
            )
        } else {
            return components_to_slash_string(&normalize_lexical_components(extract_dir));
        }
    } else {
        (raw_out_dir.to_path_buf(), extract_dir.to_path_buf())
    };

    let out_comps = normalize_lexical_components(&out_buf);
    let ext_comps = normalize_lexical_components(&ext_buf);

    let same_root = match (out_comps.first(), ext_comps.first()) {
        (Some(std::path::Component::Prefix(a)), Some(std::path::Component::Prefix(b))) => a == b,
        (Some(std::path::Component::Prefix(_)), _) | (_, Some(std::path::Component::Prefix(_))) => {
            false
        }
        _ => true,
    };
    if !same_root {
        return components_to_slash_string(&ext_comps);
    }

    let common = out_comps
        .iter()
        .zip(ext_comps.iter())
        .take_while(|(a, b)| a == b)
        .count();

    if out_comps[common..]
        .iter()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return components_to_slash_string(&ext_comps);
    }

    let mut rel_parts: Vec<String> = Vec::new();
    for _ in &out_comps[common..] {
        rel_parts.push("..".to_string());
    }
    for c in &ext_comps[common..] {
        rel_parts.push(c.as_os_str().to_string_lossy().into_owned());
    }
    rel_parts.join("/")
}

fn is_windows_reserved_device_name(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && matches!(upper.as_bytes()[3], b'1'..=b'9'))
}

fn safe_streamed_media_filename(rel_path: &str) -> Result<&str, String> {
    if rel_path.contains('\\') || rel_path.contains('\0') {
        return Err(format!(
            "unsafe extracted media path '{rel_path}': backslash or NUL not allowed"
        ));
    }
    let fname = rel_path.rsplit('/').next().unwrap_or("");
    if fname.is_empty()
        || fname == "."
        || fname == ".."
        || fname.contains(':')
        || fname.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(format!("unsafe extracted media filename '{fname}'"));
    }
    let stem = fname.split('.').next().unwrap_or(fname);
    if is_windows_reserved_device_name(stem) {
        return Err(format!("unsafe extracted media filename '{fname}'"));
    }
    let mut comps = Path::new(fname).components();
    match (comps.next(), comps.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(fname),
        _ => Err(format!("unsafe extracted media filename '{fname}'")),
    }
}

#[cfg(test)]
pub fn apply_export_md(
    input: &Path,
    output: Option<&Path>,
    extract_media_dir: Option<&Path>,
    view_raw: &str,
    frontmatter: bool,
) -> Result<(ExportMdCliReport, String), String> {
    apply_export_md_with_opts(
        input,
        output,
        extract_media_dir,
        view_raw,
        frontmatter,
        false,
        None,
    )
}

pub fn apply_export_md_with_opts(
    input: &Path,
    output: Option<&Path>,
    extract_media_dir: Option<&Path>,
    view_raw: &str,
    frontmatter: bool,
    include_comments: bool,
    section: Option<&str>,
) -> Result<(ExportMdCliReport, String), String> {
    let view = MarkdownView::parse(view_raw).map_err(|e| e.to_string())?;
    let pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;

    let (para_range, resolved_section_title) =
        if let Some(sec) = section.map(str::trim).filter(|s| !s.is_empty()) {
            let doc_xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            let styles_xml = if pkg.has_part("word/styles.xml") {
                Some(
                    pkg.read_part_string("word/styles.xml")
                        .map_err(|e| e.to_string())?,
                )
            } else {
                None
            };
            let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
            let (s_start, s_end_inc, span) =
                resolve_section_para_range(&doc_xml, styles_xml.as_deref(), &idx, sec)
                    .map_err(|e| e.to_string())?;
            (Some((s_start, s_end_inc)), Some(span.title))
        } else {
            (None, None)
        };

    let extract_media_prefix = extract_media_dir.map(|d| compute_media_prefix(output, d));

    let mut media_files_written = 0usize;
    let mut media_dir_created = false;
    let res = export_markdown_with_ext_opts(
        &PkgStore(&pkg),
        &ExportMarkdownExtOptions {
            base: ExportMarkdownOptions {
                view,
                frontmatter,
                extract_media_prefix,
            },
            include_comments,
            para_range,
        },
        &mut |rel_path, bytes| {
            if let Some(media_dir) = extract_media_dir {
                if !media_dir_created {
                    fs::create_dir_all(media_dir).map_err(|e| ReviewError::Edit(e.to_string()))?;
                    media_dir_created = true;
                }
                let fname = safe_streamed_media_filename(rel_path).map_err(ReviewError::Edit)?;
                let media_dest = media_dir.join(fname);
                if fs::symlink_metadata(&media_dest).is_ok_and(|m| m.file_type().is_symlink()) {
                    return Err(ReviewError::Edit(format!(
                        "access denied: refusing to write through symbolic link '{}'",
                        media_dest.display()
                    )));
                }
                fs::write(&media_dest, bytes).map_err(|e| ReviewError::Edit(e.to_string()))?;
                media_files_written += 1;
            }
            Ok(())
        },
    )
    .map_err(|e| e.to_string())?;

    if let Some(media_dir) = extract_media_dir
        && !media_dir_created
    {
        fs::create_dir_all(media_dir).map_err(|e| e.to_string())?;
    }

    if let Some(out_md) = output {
        if fs::symlink_metadata(out_md).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!(
                "access denied: refusing to write through symbolic link '{}'",
                out_md.display()
            ));
        }
        if let Some(parent) = out_md.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(out_md, res.markdown.as_bytes()).map_err(|e| e.to_string())?;
    }

    let rep = ExportMdCliReport {
        source: input.display().to_string(),
        output: output.map(|p| p.display().to_string()),
        extract_media_dir: extract_media_dir.map(|d| d.display().to_string()),
        view: view.as_str().to_string(),
        frontmatter,
        include_comments,
        section: resolved_section_title,
        media_files_written,
        paragraphs_exported: res.paragraphs_exported,
        tables_exported: res.tables_exported,
        headings_exported: res.headings_exported,
        lists_exported: res.lists_exported,
        math_exported: res.math_exported,
        footnotes_exported: res.footnotes_exported,
        markdown: if output.is_none() {
            Some(res.markdown.clone())
        } else {
            None
        },
    };
    Ok((rep, res.markdown))
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_export_md_with_opts(
    input: &Path,
    output: Option<&Path>,
    extract_media_dir: Option<&Path>,
    view_raw: &str,
    frontmatter: bool,
    include_comments: bool,
    section: Option<&str>,
    json_out: bool,
) -> Result<(), String> {
    let (rep, md_text) = apply_export_md_with_opts(
        input,
        output,
        extract_media_dir,
        view_raw,
        frontmatter,
        include_comments,
        section,
    )?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else if let Some(ref out_path) = rep.output {
        println!(
            "[OK] Exported Markdown (headings={}, lists={}, tables={}, math={}, media={}) -> {}",
            rep.headings_exported,
            rep.lists_exported,
            rep.tables_exported,
            rep.math_exported,
            rep.media_files_written,
            escape_terminal_text(out_path)
        );
    } else {
        let safe_md = escape_terminal_multiline(&md_text);
        crate::output::write_stdout_str(&safe_md)
            .map_err(|e| format!("stdout write error: {e}"))?;
    }
    Ok(())
}

pub fn cmd_list_ls(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let numbering_xml = if pkg.has_part("word/numbering.xml") {
        Some(
            pkg.read_part_string("word/numbering.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let items =
        list_numbered_paragraphs(&doc_xml, numbering_xml.as_deref()).map_err(|e| e.to_string())?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&items).map_err(|e| e.to_string())?
        );
    } else if items.is_empty() {
        println!("No native Word list paragraphs found.");
    } else {
        for item in items {
            println!(
                "[p{} | numId={} ilvl={} fmt={}] {}",
                item.para_idx,
                item.num_id,
                item.ilvl,
                escape_terminal_text(item.num_fmt.as_deref().unwrap_or("-")),
                escape_terminal_text(&item.text)
            );
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct ListAddCliReport {
    pub num_id: u64,
    pub abstract_num_id: u64,
    pub items_inserted: usize,
    pub first_para_idx: usize,
    pub kind: ListKind,
    pub dry_run: bool,
    pub destination: Option<String>,
}

fn parse_list_item_pieces<'a>(
    pieces: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<ListItemInput>, String> {
    let mut out = Vec::new();
    for piece in pieces {
        let trimmed = piece.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((lvl_str, txt)) = trimmed.split_once(':') {
            let l = lvl_str.trim();
            if l.len() == 1 && matches!(l.as_bytes()[0], b'0'..=b'8') {
                let lvl = l.as_bytes()[0] - b'0';
                out.push(ListItemInput {
                    text: txt.trim().to_string(),
                    level: lvl,
                });
                continue;
            }
        }
        out.push(ListItemInput {
            text: trimmed.to_string(),
            level: 0,
        });
    }
    if out.is_empty() {
        return Err("must provide at least one non-empty list item".to_string());
    }
    Ok(out)
}

pub fn parse_list_items_vec(items_raw: &[String]) -> Result<Vec<ListItemInput>, String> {
    parse_list_item_pieces(items_raw.iter().map(String::as_str))
}

pub fn parse_list_items_input(
    items_raw: &[String],
    delimiter: &str,
) -> Result<Vec<ListItemInput>, String> {
    if delimiter.is_empty() {
        return Err("delimiter must not be empty".to_string());
    }
    parse_list_item_pieces(items_raw.iter().flat_map(|chunk| chunk.split(delimiter)))
}

pub fn apply_list_add(
    pkg: &mut DocxPackage,
    kind_raw: &str,
    after: Option<&str>,
    items: &[ListItemInput],
) -> Result<(wordx_review::AddListResult, ListKind), String> {
    apply_list_add_with_opts(pkg, kind_raw, after, items, &AddListOptions::default())
}

pub fn apply_list_add_with_opts(
    pkg: &mut DocxPackage,
    kind_raw: &str,
    after: Option<&str>,
    items: &[ListItemInput],
    list_opts: &AddListOptions,
) -> Result<(wordx_review::AddListResult, ListKind), String> {
    let kind = ListKind::parse(kind_raw).map_err(|e| e.to_string())?;
    let after_sel = after
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            let is_para = s.starts_with("id:")
                || s.starts_with("bm:")
                || (s.starts_with('p')
                    && s.len() > 1
                    && s[1..].chars().all(|c| c.is_ascii_digit()))
                || s.chars().all(|c| c.is_ascii_digit());
            if is_para {
                ParaSelector::from_args(Some(s), None).map_err(|e| e.to_string())
            } else {
                ParaSelector::from_args(None, Some(s)).map_err(|e| e.to_string())
            }
        })
        .transpose()?;

    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let existing_numbering = if pkg.has_part("word/numbering.xml") {
        Some(
            pkg.read_part_string("word/numbering.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let ct_xml = pkg
        .read_part_string("[Content_Types].xml")
        .map_err(|e| e.to_string())?;
    let rels_xml = if pkg.has_part("word/_rels/document.xml.rels") {
        pkg.read_part_string("word/_rels/document.xml.rels")
            .map_err(|e| e.to_string())?
    } else {
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#.to_string()
    };

    let res = add_list_items_with_opts(
        &doc_xml,
        existing_numbering.as_deref(),
        &ct_xml,
        &rels_xml,
        after_sel.as_ref(),
        items,
        kind,
        list_opts,
    )
    .map_err(|e| e.to_string())?;

    pkg.set_part_string("word/document.xml", &res.updated_doc_xml);
    pkg.set_part_string("word/numbering.xml", &res.updated_numbering_xml);
    pkg.set_part_string("[Content_Types].xml", &res.updated_content_types_xml);
    pkg.set_part_string("word/_rels/document.xml.rels", &res.updated_rels_xml);

    Ok((res, kind))
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_list_add(
    input: &Path,
    output: Option<&Path>,
    kind_raw: &str,
    after: Option<&str>,
    items_raw: &[String],
    delimiter: &str,
    num_id: Option<u64>,
    restart: bool,
    start: Option<u64>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let items = parse_list_items_input(items_raw, delimiter)?;
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let list_opts = AddListOptions {
        num_id,
        restart,
        start,
    };
    let (res, kind) = apply_list_add_with_opts(&mut pkg, kind_raw, after, &items, &list_opts)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let rep = ListAddCliReport {
        num_id: res.num_id,
        abstract_num_id: res.abstract_num_id,
        items_inserted: res.items_inserted,
        first_para_idx: res.first_para_idx,
        kind,
        dry_run,
        destination: save_rep
            .as_ref()
            .map(|r| r.destination.display().to_string()),
    };

    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Inserted {} {:?} list item(s) starting at p{} (numId={}){}",
            rep.items_inserted,
            rep.kind,
            rep.first_para_idx,
            rep.num_id,
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct ListRestartCliReport {
    pub new_num_id: u64,
    pub abstract_num_id: u64,
    pub start: u64,
    pub paragraphs_updated: usize,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn apply_list_restart(
    pkg: &mut DocxPackage,
    range: &str,
    start: u64,
) -> Result<RestartListResult, String> {
    if !pkg.has_part("word/numbering.xml") {
        return Err("document has no word/numbering.xml".to_string());
    }
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let (start_p, end_excl) = parse_range(Some(range), idx.paragraphs.len())?;
    if end_excl <= start_p {
        return Err(format!("empty or invalid paragraph range '{range}'"));
    }
    let numbering_xml = pkg
        .read_part_string("word/numbering.xml")
        .map_err(|e| e.to_string())?;
    let res = restart_list_range(&doc_xml, &numbering_xml, start_p, end_excl - 1, start)
        .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &res.updated_doc_xml);
    pkg.set_part_string("word/numbering.xml", &res.updated_numbering_xml);
    Ok(res)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_list_restart(
    input: &Path,
    output: Option<&Path>,
    range: &str,
    start: u64,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_list_restart(&mut pkg, range, start)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let rep = ListRestartCliReport {
        new_num_id: res.new_num_id,
        abstract_num_id: res.abstract_num_id,
        start: res.start,
        paragraphs_updated: res.paragraphs_updated,
        dry_run,
        destination: save_rep
            .as_ref()
            .map(|r| r.destination.display().to_string()),
    };

    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Restarted {} numbered paragraph(s) at {} with new numId={} (abstractNumId={}){}",
            rep.paragraphs_updated,
            rep.start,
            rep.new_num_id,
            rep.abstract_num_id,
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Content Controls (<w:sdt>)
// ---------------------------------------------------------------------------

pub fn cmd_sdt_list(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let items = sdt_list(&doc_xml).map_err(|e| e.to_string())?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&items).map_err(|e| e.to_string())?
        );
    } else if items.is_empty() {
        println!("No content controls (<w:sdt>) found.");
    } else {
        for item in items {
            let mut meta = Vec::new();
            if let Some(id) = item.id.as_deref() {
                meta.push(format!("id={}", escape_terminal_text(id)));
            }
            if let Some(tag) = item.tag.as_deref() {
                meta.push(format!("tag={}", escape_terminal_text(tag)));
            }
            if let Some(alias) = item.alias.as_deref() {
                meta.push(format!("alias={}", escape_terminal_text(alias)));
            }
            if item.locked {
                meta.push(format!(
                    "locked={}",
                    escape_terminal_text(item.lock.as_deref().unwrap_or("true"))
                ));
            }
            if item.has_data_binding {
                meta.push("dataBinding".to_string());
            }
            let meta_str = if meta.is_empty() {
                String::new()
            } else {
                format!(" ({})", meta.join(", "))
            };
            println!(
                "#{} [{:?}]{}: {}",
                item.idx,
                item.kind,
                meta_str,
                escape_terminal_text(&item.text_preview)
            );
        }
    }
    Ok(())
}

pub fn cmd_sdt_get(
    path: &Path,
    idx: Option<usize>,
    id: Option<&str>,
    tag: Option<&str>,
    alias: Option<&str>,
    json_out: bool,
) -> Result<(), String> {
    let selector = SdtSelector::from_args(idx, id, tag, alias).map_err(|e| e.to_string())?;
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let detail = sdt_get(&doc_xml, &selector).map_err(|e| e.to_string())?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&detail).map_err(|e| e.to_string())?
        );
    } else {
        let loc = detail
            .para_idx
            .map(|p| format!("p{p}"))
            .unwrap_or_else(|| "doc".to_string());
        println!(
            "#{} [{:?}] ({loc}, locked={}, dataBinding={}):\n{}",
            detail.idx,
            detail.kind,
            detail.locked,
            detail.has_data_binding,
            escape_terminal_multiline(&detail.text)
        );
    }
    Ok(())
}

pub fn apply_sdt_set(
    pkg: &mut DocxPackage,
    idx: Option<usize>,
    id: Option<&str>,
    tag: Option<&str>,
    alias: Option<&str>,
    text: &str,
    force: bool,
) -> Result<SdtSetReport, String> {
    let selector = SdtSelector::from_args(idx, id, tag, alias).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let (updated_doc, rep) =
        sdt_set(&doc_xml, &selector, text, force).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated_doc);
    Ok(rep)
}

#[derive(Debug, Serialize)]
pub struct SdtSetCliReport {
    #[serde(flatten)]
    pub report: SdtSetReport,
    pub dry_run: bool,
    pub destination: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_sdt_set(
    input: &Path,
    output: Option<&Path>,
    idx: Option<usize>,
    id: Option<&str>,
    tag: Option<&str>,
    alias: Option<&str>,
    text: &str,
    force: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_sdt_set(&mut pkg, idx, id, tag, alias, text, force)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let out = SdtSetCliReport {
        report: rep,
        dry_run,
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };

    if json_out {
        emit_write_json(&out, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Updated SDT #{} [{:?}]: {:?} -> {:?}{}",
            out.report.idx,
            out.report.kind,
            out.report.previous_text,
            out.report.new_text,
            out.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Bookmarks (<w:bookmarkStart> / <w:bookmarkEnd>)
// ---------------------------------------------------------------------------

pub fn cmd_bookmark_list(
    path: &Path,
    include_internal: bool,
    json_out: bool,
) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let items = list_bookmarks(&doc_xml, include_internal).map_err(|e| e.to_string())?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&items).map_err(|e| e.to_string())?
        );
    } else if items.is_empty() {
        println!("No bookmarks found.");
    } else {
        for bm in items {
            let start = bm
                .start_para
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "?".to_string());
            let end = bm
                .end_para
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "?".to_string());
            let status = if bm.paired { "paired" } else { "unpaired" };
            println!(
                "id={} name={:?} ({start}..{end}, {status})",
                escape_terminal_text(&bm.id),
                escape_terminal_text(&bm.name)
            );
        }
    }
    Ok(())
}

pub fn apply_bookmark_add(
    pkg: &mut DocxPackage,
    para: Option<&str>,
    anchor: Option<&str>,
    name: &str,
    target_text: Option<&str>,
) -> Result<AddBookmarkResult, String> {
    let selector = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let res = add_bookmark(&doc_xml, &selector, name, target_text).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &res.updated_doc_xml);
    Ok(res)
}

#[derive(Debug, Serialize)]
pub struct BookmarkAddCliReport {
    pub id: String,
    pub name: String,
    pub para_idx: usize,
    pub dry_run: bool,
    pub destination: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_bookmark_add(
    input: &Path,
    output: Option<&Path>,
    para: Option<&str>,
    anchor: Option<&str>,
    name: &str,
    target_text: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_bookmark_add(&mut pkg, para, anchor, name, target_text)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let out = BookmarkAddCliReport {
        id: res.id,
        name: res.name,
        para_idx: res.para_idx,
        dry_run,
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };

    if json_out {
        emit_write_json(&out, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Added bookmark {:?} (id={}) at p{}{}",
            out.name,
            out.id,
            out.para_idx,
            out.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn apply_bookmark_delete(
    pkg: &mut DocxPackage,
    name: Option<&str>,
    id: Option<&str>,
) -> Result<DeleteBookmarkResult, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let res = delete_bookmark(&doc_xml, name, id).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &res.updated_doc_xml);
    Ok(res)
}

#[derive(Debug, Serialize)]
pub struct BookmarkDeleteCliReport {
    pub removed_starts: usize,
    pub removed_ends: usize,
    pub ids: Vec<String>,
    pub names: Vec<String>,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn cmd_bookmark_delete(
    input: &Path,
    output: Option<&Path>,
    name: Option<&str>,
    id: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_bookmark_delete(&mut pkg, name, id)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let out = BookmarkDeleteCliReport {
        removed_starts: res.removed_starts,
        removed_ends: res.removed_ends,
        ids: res.ids,
        names: res.names,
        dry_run,
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };

    if json_out {
        emit_write_json(&out, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Removed {} start(s) and {} end(s) for bookmark(s) {:?}{}",
            out.removed_starts,
            out.removed_ends,
            out.ids,
            out.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn apply_meta_get(pkg: &DocxPackage) -> Result<MetaGetReport, String> {
    let parts = pkg
        .read_parts_batch_strings(&[
            "docProps/core.xml",
            "docProps/app.xml",
            "docProps/custom.xml",
        ])
        .map_err(|e| e.to_string())?;
    inspect_full_metadata(
        parts.get("docProps/core.xml").map(String::as_str),
        parts.get("docProps/app.xml").map(String::as_str),
        parts.get("docProps/custom.xml").map(String::as_str),
    )
    .map_err(|e| e.to_string())
}

pub fn apply_meta_set_pkg(
    pkg: &mut DocxPackage,
    spec: &MetaSetSpec,
) -> Result<MetaSetResult, String> {
    let parts = pkg
        .read_parts_batch_strings(&[
            "docProps/core.xml",
            "docProps/app.xml",
            "docProps/custom.xml",
            "_rels/.rels",
            "[Content_Types].xml",
        ])
        .map_err(|e| e.to_string())?;
    let res = apply_meta_set(
        parts.get("docProps/core.xml").map(String::as_str),
        parts.get("docProps/app.xml").map(String::as_str),
        parts.get("docProps/custom.xml").map(String::as_str),
        parts.get("_rels/.rels").map(String::as_str),
        parts.get("[Content_Types].xml").map(String::as_str),
        spec,
    )
    .map_err(|e| e.to_string())?;
    if let Some(ref xml) = res.updated_core_xml {
        pkg.set_part_string("docProps/core.xml", xml);
    }
    if let Some(ref xml) = res.updated_app_xml {
        pkg.set_part_string("docProps/app.xml", xml);
    }
    if let Some(ref xml) = res.updated_custom_xml {
        pkg.set_part_string("docProps/custom.xml", xml);
    }
    if let Some(ref xml) = res.updated_root_rels_xml {
        pkg.set_part_string("_rels/.rels", xml);
    }
    if let Some(ref xml) = res.updated_content_types_xml {
        pkg.set_part_string("[Content_Types].xml", xml);
    }
    Ok(res)
}

fn ensure_custom_override_in_ct(
    ct_xml: &str,
    part_name: &str,
    content_type: &str,
) -> Result<(String, bool), String> {
    let expanded = expand_self_closing_root_tag(ct_xml, "Types");
    let mut reader = quick_xml::Reader::from_str(&expanded);
    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Eof) => break,
            Ok(quick_xml::events::Event::Start(ref e))
            | Ok(quick_xml::events::Event::Empty(ref e))
                if e.local_name().as_ref() == "Override" =>
            {
                if e.attributes().flatten().any(|a| {
                    a.key.as_ref() == "PartName" && wordx_span::decode_attr_lossy(&a) == part_name
                }) {
                    return Ok((expanded.clone(), expanded != ct_xml));
                }
            }
            Err(e) => return Err(e.to_string()),
            _ => {}
        }
    }
    let close_idx = expanded
        .rfind("</Types>")
        .ok_or_else(|| "missing </Types> in [Content_Types].xml".to_string())?;
    let tag = format!(
        r#"<Override PartName="{}" ContentType="{}"/>"#,
        wordx_span::escape_xml_attr(part_name),
        wordx_span::escape_xml_attr(content_type)
    );
    let mut out = String::with_capacity(expanded.len() + tag.len());
    out.push_str(&expanded[..close_idx]);
    out.push_str(&tag);
    out.push_str(&expanded[close_idx..]);
    Ok((out, true))
}

fn ensure_custom_rel_in_rels(
    rels_xml: &str,
    rel_type: &str,
    target: &str,
) -> Result<(String, bool), String> {
    let expanded = expand_self_closing_root_tag(rels_xml, "Relationships");
    let records = parse_rel_records(&expanded)?;
    if records
        .iter()
        .any(|r| r.rel_type == rel_type && r.target == target)
    {
        return Ok((expanded.clone(), expanded != rels_xml));
    }
    let max_id = records
        .iter()
        .filter_map(|r| {
            r.id.strip_prefix("rId")
                .and_then(|d| d.parse::<usize>().ok())
        })
        .max()
        .unwrap_or(0);
    let close_idx = expanded
        .rfind("</Relationships>")
        .ok_or_else(|| "missing </Relationships> in word/_rels/document.xml.rels".to_string())?;
    let tag = format!(
        r#"<Relationship Id="rId{}" Type="{}" Target="{}"/>"#,
        max_id + 1,
        wordx_span::escape_xml_attr(rel_type),
        wordx_span::escape_xml_attr(target)
    );
    let mut out = String::with_capacity(expanded.len() + tag.len());
    out.push_str(&expanded[..close_idx]);
    out.push_str(&tag);
    out.push_str(&expanded[close_idx..]);
    Ok((out, true))
}

fn collect_ref_theme_parts(ref_pkg: &DocxPackage) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    if ref_pkg.has_part("word/_rels/document.xml.rels") {
        let rels_xml = ref_pkg
            .read_part_string("word/_rels/document.xml.rels")
            .map_err(|e| e.to_string())?;
        for rec in parse_rel_records(&rels_xml)? {
            if rec.rel_type.trim().ends_with("/theme") && rec.target_mode.is_none() {
                let norm = rec.target.trim().replace('\\', "/");
                let part = if let Some(s) = norm.strip_prefix('/') {
                    s.to_string()
                } else if norm.starts_with("word/") {
                    norm
                } else {
                    format!("word/{norm}")
                };
                if ref_pkg.has_part(&part) && !out.contains(&part) {
                    out.push(part);
                }
            }
        }
    }
    let mut extra: Vec<String> = ref_pkg
        .part_names()
        .into_iter()
        .filter(|p| p.starts_with("word/theme/") && p.ends_with(".xml") && !out.contains(p))
        .collect();
    extra.sort_by(|a, b| natural_part_sort_key(a).cmp(&natural_part_sort_key(b)));
    out.extend(extra);
    Ok(out)
}

pub fn apply_style_import_pkg(
    pkg: &mut DocxPackage,
    ref_pkg: &DocxPackage,
    style_ids: &[String],
    include_theme: bool,
    overwrite: bool,
) -> Result<StyleImportReport, String> {
    if !ref_pkg.has_part("word/styles.xml") {
        return Err("reference .docx is missing word/styles.xml".to_string());
    }
    let ref_styles = ref_pkg
        .read_part_string("word/styles.xml")
        .map_err(|e| e.to_string())?;
    let target_parts = pkg
        .read_parts_batch_strings(&[
            "word/styles.xml",
            "[Content_Types].xml",
            "word/_rels/document.xml.rels",
        ])
        .map_err(|e| e.to_string())?;
    let orig_styles = target_parts.get("word/styles.xml");
    let had_styles = orig_styles.is_some();

    let (updated_styles, mut rep) = import_styles_xml(
        orig_styles.map(String::as_str),
        &ref_styles,
        &StyleImportOptions {
            style_ids: style_ids.to_vec(),
            overwrite,
        },
    )
    .map_err(|e| e.to_string())?;

    let defaults_added = style_ids.is_empty()
        && orig_styles.is_some_and(|s| {
            (!s.contains("<w:docDefaults") && updated_styles.contains("<w:docDefaults"))
                || (!s.contains("<w:latentStyles") && updated_styles.contains("<w:latentStyles"))
        });
    let styles_equivalent = orig_styles.is_some_and(|orig| {
        orig.as_str() == updated_styles.as_str()
            || (rep.imported_styles.is_empty()
                && !defaults_added
                && !rep.overwritten_styles.is_empty()
                && import_styles_xml(
                    Some(orig),
                    orig,
                    &StyleImportOptions {
                        style_ids: rep.overwritten_styles.clone(),
                        overwrite: true,
                    },
                )
                .is_ok_and(|(self_rebuilt, _)| self_rebuilt == updated_styles))
    });
    let styles_modified = (!had_styles
        || !rep.imported_styles.is_empty()
        || !rep.overwritten_styles.is_empty()
        || defaults_added)
        && !styles_equivalent;
    if styles_modified {
        pkg.set_part_string("word/styles.xml", &updated_styles);
    }

    let mut cur_ct = target_parts.get("[Content_Types].xml").cloned();
    let mut ct_changed = false;
    let had_doc_rels = target_parts.contains_key("word/_rels/document.xml.rels");
    let mut cur_rels: Option<String> = target_parts.get("word/_rels/document.xml.rels").cloned();
    let mut rels_changed = false;

    if !had_styles {
        if let Some(ref ct) = cur_ct {
            let expanded = expand_self_closing_root_tag(ct, "Types");
            let (next_ct, changed) =
                ensure_styles_in_content_types(&expanded).map_err(|e| e.to_string())?;
            if changed {
                cur_ct = Some(next_ct);
                ct_changed = true;
            }
        }
        let (base_rels, rels_expanded) = match cur_rels {
            Some(ref r) => {
                let exp = expand_self_closing_root_tag(r, "Relationships");
                let ch = exp != *r;
                (exp, ch)
            }
            None => ensure_doc_rels_xml(pkg)?,
        };
        let (next_rels, changed) = ensure_styles_in_rels(&base_rels).map_err(|e| e.to_string())?;
        if changed || rels_expanded || !had_doc_rels {
            cur_rels = Some(next_rels);
            rels_changed = true;
        }
    }

    let mut theme_written = false;
    if include_theme {
        let ref_themes = collect_ref_theme_parts(ref_pkg)?;
        const THEME_CT: &str = "application/vnd.openxmlformats-officedocument.theme+xml";
        const THEME_REL: &str =
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme";
        for theme_part in ref_themes {
            let target_has_theme = pkg.has_part(&theme_part);
            if !target_has_theme || overwrite {
                let theme_bytes = ref_pkg
                    .read_part_bytes(&theme_part)
                    .map_err(|e| e.to_string())?;
                let existing_same = target_has_theme
                    && pkg.read_part_bytes(&theme_part).ok().as_deref()
                        == Some(theme_bytes.as_slice());
                if !existing_same {
                    pkg.set_part_bytes(&theme_part, theme_bytes);
                    rep.theme_imported = true;
                    theme_written = true;
                }
                if !target_has_theme || !existing_same {
                    if let Some(ref ct) = cur_ct {
                        let (next_ct, changed) =
                            ensure_custom_override_in_ct(ct, &format!("/{theme_part}"), THEME_CT)?;
                        if changed {
                            cur_ct = Some(next_ct);
                            ct_changed = true;
                        }
                    }
                    let rel_target = theme_part.strip_prefix("word/").unwrap_or(&theme_part);
                    let (base_rels, rels_expanded) = match cur_rels {
                        Some(ref r) => {
                            let exp = expand_self_closing_root_tag(r, "Relationships");
                            let ch = exp != *r;
                            (exp, ch)
                        }
                        None => ensure_doc_rels_xml(pkg)?,
                    };
                    let (next_rels, changed) =
                        ensure_custom_rel_in_rels(&base_rels, THEME_REL, rel_target)?;
                    if changed || rels_expanded || !had_doc_rels {
                        cur_rels = Some(next_rels);
                        rels_changed = true;
                    }
                }
            }
        }
    }

    if ct_changed
        && (styles_modified || theme_written)
        && let Some(ct) = cur_ct
    {
        pkg.set_part_string("[Content_Types].xml", &ct);
    }
    if rels_changed
        && (styles_modified || theme_written)
        && let Some(rels) = cur_rels
    {
        pkg.set_part_string("word/_rels/document.xml.rels", &rels);
    }

    Ok(rep)
}

pub fn parse_custom_kv_args(raw_pairs: &[String]) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::with_capacity(raw_pairs.len());
    for raw in raw_pairs {
        let Some((k, v)) = raw.split_once('=') else {
            return Err(format!("invalid --custom '{raw}': expected key=value"));
        };
        let key = k.trim();
        if key.is_empty() {
            return Err(format!("invalid --custom '{raw}': key cannot be empty"));
        }
        out.push((key.to_string(), v.to_string()));
    }
    Ok(out)
}

pub fn parse_custom_json_value(cval: &serde_json::Value) -> Result<Vec<(String, String)>, String> {
    match cval {
        serde_json::Value::Object(map) => {
            let mut pairs = Vec::with_capacity(map.len());
            for (k, v) in map {
                let s = match v {
                    serde_json::Value::String(s) => s.clone(),
                    serde_json::Value::Number(n) => n.to_string(),
                    serde_json::Value::Bool(b) => b.to_string(),
                    serde_json::Value::Null => String::new(),
                    _ => {
                        return Err(format!("custom property '{k}' must be scalar"));
                    }
                };
                pairs.push((k.clone(), s));
            }
            Ok(pairs)
        }
        serde_json::Value::Array(arr) => {
            let mut raw = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    "'custom' array entries must be 'key=value' strings".to_string()
                })?;
                raw.push(s.to_string());
            }
            parse_custom_kv_args(&raw)
        }
        _ => Err("'custom' must be an object or array of 'key=value' strings".to_string()),
    }
}

pub fn cmd_meta_get(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let rep = apply_meta_get(&pkg)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "title={:?}, creator={:?}, subject={:?}, keywords={:?}, category={:?}, last_modified_by={:?}, company={:?}, manager={:?}",
            rep.core_app.title.as_deref().map(escape_terminal_text),
            rep.core_app.creator.as_deref().map(escape_terminal_text),
            rep.core_app.subject.as_deref().map(escape_terminal_text),
            rep.core_app.keywords.as_deref().map(escape_terminal_text),
            rep.core_app.category.as_deref().map(escape_terminal_text),
            rep.core_app
                .last_modified_by
                .as_deref()
                .map(escape_terminal_text),
            rep.core_app.company.as_deref().map(escape_terminal_text),
            rep.core_app.manager.as_deref().map(escape_terminal_text),
        );
        if !rep.custom.is_empty() {
            let safe_custom: Vec<(String, String)> = rep
                .custom
                .iter()
                .map(|(k, v)| {
                    (
                        escape_terminal_text(k).into_owned(),
                        escape_terminal_text(v).into_owned(),
                    )
                })
                .collect();
            println!("custom={safe_custom:?}");
        }
        if rep.zotero_pref_count > 0 {
            println!("zotero_pref_chunks={}", rep.zotero_pref_count);
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct MetaSetCliReport {
    pub core_fields_set: Vec<String>,
    pub app_fields_set: Vec<String>,
    pub custom_fields_set: Vec<String>,
    pub zotero_prefs_preserved: usize,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn cmd_meta_set(
    input: &Path,
    output: Option<&Path>,
    spec: MetaSetSpec,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_meta_set_pkg(&mut pkg, &spec)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    let out = MetaSetCliReport {
        core_fields_set: res.core_fields_set,
        app_fields_set: res.app_fields_set,
        custom_fields_set: res.custom_fields_set,
        zotero_prefs_preserved: res.zotero_prefs_preserved,
        dry_run: save_rep.is_none(),
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };
    if json_out {
        emit_write_json(&out, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Updated metadata (core={:?}, app={:?}, custom={:?}, zotero_prefs_preserved={}){}",
            out.core_fields_set,
            out.app_fields_set,
            out.custom_fields_set,
            out.zotero_prefs_preserved,
            out.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct StyleImportCliReport {
    #[serde(flatten)]
    pub report: StyleImportReport,
    pub dry_run: bool,
    pub destination: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_style_import(
    input: &Path,
    output: Option<&Path>,
    from_path: &Path,
    style_ids: &[String],
    include_theme: bool,
    overwrite: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let has_if_match = commit.expected_sha256.is_some();
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let ref_pkg = DocxPackage::open(from_path).map_err(|e| e.to_string())?;
    let rep = apply_style_import_pkg(&mut pkg, &ref_pkg, style_ids, include_theme, overwrite)?;
    let save_rep = if !pkg.modified_part_names().is_empty() || output.is_some() || has_if_match {
        commit_package(&mut pkg, input, dest, false, commit)?
    } else {
        None
    };
    let out = StyleImportCliReport {
        report: rep,
        dry_run,
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };
    if json_out {
        emit_write_json(&out, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Imported styles (imported={}, overwritten={}, skipped={}, deps={}, theme_imported={}){}",
            out.report.imported_styles.len(),
            out.report.overwritten_styles.len(),
            out.report.skipped_styles.len(),
            out.report.transitive_dependencies.len(),
            out.report.theme_imported,
            out.destination
                .as_deref()
                .map(|d| format!(" -> {}", escape_terminal_text(d)))
                .unwrap_or_default()
        );
    }
    Ok(())
}

impl SplitPackageWrite for PkgStore<DocxPackage> {
    fn remove_part(&mut self, name: &str) {
        self.0.remove_part(name);
    }

    fn part_size(&self, name: &str) -> Option<u64> {
        self.0.part_size(name).ok()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SplitCliReport {
    #[serde(flatten)]
    pub report: SplitReport,
    pub dry_run: bool,
    pub out_dir: String,
    pub output_files: Vec<String>,
}

/// Staged, pre-validated split package outputs ready to be written atomically.
pub struct PreparedSplit {
    out_dir: PathBuf,
    planned_paths: Vec<PathBuf>,
    outputs: Vec<SplitSliceOutput<PkgStore<DocxPackage>>>,
    pub report: SplitReport,
    dry_run: bool,
}

impl PreparedSplit {
    /// Returns the planned destination file paths for all split slices.
    pub fn planned_paths(&self) -> &[PathBuf] {
        &self.planned_paths
    }

    /// Writes the staged split packages to disk (or returns a dry-run report without disk I/O).
    pub fn write(self) -> Result<SplitCliReport, String> {
        if !self.dry_run {
            fs::create_dir_all(&self.out_dir).map_err(|e| {
                format!(
                    "failed creating output directory '{}': {e}",
                    self.out_dir.display()
                )
            })?;
            for (out, dest) in self.outputs.into_iter().zip(&self.planned_paths) {
                out.package
                    .0
                    .save_atomic(
                        dest,
                        SaveOptions {
                            session_backup: false,
                            strip_quarantine: true,
                            expected_sha256: None,
                        },
                    )
                    .map_err(|e| e.to_string())?;
            }
        }

        let output_files = self
            .planned_paths
            .iter()
            .map(|p| p.display().to_string())
            .collect();

        Ok(SplitCliReport {
            report: self.report,
            dry_run: self.dry_run,
            out_dir: self.out_dir.display().to_string(),
            output_files,
        })
    }
}

/// Validates `--if-match`, splits `pkg` in memory, runs pre-write gates on every slice,
/// and stages outputs without writing to disk.
#[allow(clippy::too_many_arguments)]
pub fn prepare_split(
    input: &Path,
    pkg: &DocxPackage,
    out_dir: &Path,
    by_raw: Option<&str>,
    ranges: Option<&str>,
    prefix_opt: Option<&str>,
    force: bool,
    dry_run: bool,
    expected_sha256: Option<&str>,
) -> Result<PreparedSplit, String> {
    if let Some(expected) = expected_sha256 {
        let expected_norm = expected.trim().to_ascii_lowercase();
        let actual = sha256_file_hex(input).map_err(|e| e.to_string())?;
        if actual != expected_norm {
            return Err(format!(
                "concurrent modification detected (CONFLICT_SHA256): expected SHA-256 '{expected_norm}', got '{actual}'"
            ));
        }
    }

    let by = by_raw
        .map(SplitByKind::parse)
        .transpose()
        .map_err(|e| e.to_string())?;
    let prefix = prefix_opt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            input
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "part".to_string());

    let opts = SplitOptions {
        by,
        ranges: ranges.map(str::to_string),
        prefix,
    };

    let (report, outputs) = split_package(&PkgStore(pkg), &opts, || Ok(PkgStore(pkg.clone())))
        .map_err(|e| e.to_string())?;

    let mut planned_paths = Vec::with_capacity(outputs.len());
    for out in &outputs {
        let doc_xml = out
            .package
            .0
            .read_part_string("word/document.xml")
            .map_err(|e| e.to_string())?;
        let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
        if !idx.ignorable_ok {
            return Err(format!(
                "pre-write gate blocked split slice '{}': missing mc:Ignorable namespaces {:?}",
                out.info.file_name, idx.missing_ignorable_prefixes
            ));
        }
        let cite_rep = validate_citations(&doc_xml, &idx);
        if !cite_rep.is_ok() {
            return Err(format!(
                "pre-write gate blocked split slice '{}': {} corrupted citation field(s)",
                out.info.file_name,
                cite_rep.errors.len()
            ));
        }

        let dest = out_dir.join(&out.info.file_name);
        if !dry_run && dest.exists() && !force {
            return Err(format!(
                "destination '{}' already exists (pass --force to overwrite)",
                dest.display()
            ));
        }
        planned_paths.push(dest);
    }

    Ok(PreparedSplit {
        out_dir: out_dir.to_path_buf(),
        planned_paths,
        outputs,
        report,
        dry_run,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn apply_split_and_write(
    input: &Path,
    pkg: &DocxPackage,
    out_dir: &Path,
    by_raw: Option<&str>,
    ranges: Option<&str>,
    prefix_opt: Option<&str>,
    force: bool,
    dry_run: bool,
    expected_sha256: Option<&str>,
) -> Result<SplitCliReport, String> {
    prepare_split(
        input,
        pkg,
        out_dir,
        by_raw,
        ranges,
        prefix_opt,
        force,
        dry_run,
        expected_sha256,
    )?
    .write()
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_split(
    input: &Path,
    out_dir: &Path,
    by_raw: Option<&str>,
    ranges: Option<&str>,
    prefix: Option<&str>,
    force: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let sha256_before = sha256_file_hex(input).ok();
    let pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_split_and_write(
        input,
        &pkg,
        out_dir,
        by_raw,
        ranges,
        prefix,
        force,
        commit.dry_run,
        commit.expected_sha256.as_deref(),
    )?;

    if json_out {
        let hashes = WriteHashes {
            sha256_before: sha256_before.clone(),
            sha256_after: if rep.dry_run { None } else { sha256_before },
        };
        emit_write_json_with_hashes(&rep, &hashes)?;
    } else {
        let tag = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{tag} Split {} into {} file(s) (mode={}, pruned_media={}) -> {}",
            input.display(),
            rep.report.chunks_created,
            rep.report.mode,
            rep.report.total_pruned_media_parts,
            rep.out_dir
        );
        for (slice, path) in rep.report.slices.iter().zip(&rep.output_files) {
            println!(
                "  [{}] {} (paras={}) -> {}",
                slice.index + 1,
                slice.label,
                slice.para_count,
                path
            );
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct MathInsertNumberedCliReport {
    #[serde(flatten)]
    pub report: NumberedEqReport,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn apply_math_insert_numbered(
    pkg: &mut DocxPackage,
    after: Option<&str>,
    before: Option<&str>,
    latex: &str,
    label: Option<&str>,
    layout_raw: Option<&str>,
    seq: bool,
) -> Result<NumberedEqReport, String> {
    let (selector_raw, is_before) = match (after, before) {
        (Some(a), None) => (a, false),
        (None, Some(b)) => (b, true),
        (Some(_), Some(_)) => {
            return Err("specify either --after or --before, not both".to_string());
        }
        (None, None) => {
            return Err("either --after <P> or --before <P> is required".to_string());
        }
    };
    let selector = ParaSelector::from_flexible(selector_raw).map_err(|e| e.to_string())?;
    let layout = layout_raw
        .map(NumberedEqLayout::parse)
        .transpose()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();

    let (clean_latex, _) = strip_outer_math_delimiters(latex).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let (updated, rep) = insert_numbered_equation(
        &doc_xml,
        &selector,
        is_before,
        clean_latex,
        &NumberedEqOptions {
            layout,
            label: label.map(str::to_string),
            seq,
        },
    )
    .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    if seq {
        if pkg.has_part("word/settings.xml") {
            enable_update_fields_in_settings(pkg)?;
        } else {
            pkg.set_part_string(
                "word/settings.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                    r#"<w:updateFields w:val="true"/>"#,
                    r#"</w:settings>"#,
                ),
            );
            ensure_settings_part_registered(pkg)?;
        }
    }
    Ok(rep)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_math_insert_numbered(
    input: &Path,
    output: Option<&Path>,
    after: Option<&str>,
    before: Option<&str>,
    latex: &str,
    label: Option<&str>,
    layout_raw: Option<&str>,
    seq: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_math_insert_numbered(&mut pkg, after, before, latex, label, layout_raw, seq)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    let out = MathInsertNumberedCliReport {
        report: rep,
        dry_run: save_rep.is_none(),
        destination: save_rep
            .as_ref()
            .map(|r| r.destination.display().to_string()),
    };

    if json_out {
        emit_write_json(&out, dest, dry_run, save_rep.as_ref())?;
    } else {
        let tag = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let tail = out
            .destination
            .as_deref()
            .map(|d| format!(" -> {d}"))
            .unwrap_or_default();
        println!(
            "{tag} Inserted numbered equation {} (layout={}, seq={}, width={} dxa, p{}){tail}",
            out.report.label,
            out.report.layout,
            out.report.seq,
            out.report.printable_width_dxa,
            out.report.para_idx,
        );
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct MathEditCliReport {
    #[serde(flatten)]
    pub report: MathEditReport,
    pub part: String,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn parse_math_selector(
    index: Option<usize>,
    para: Option<&str>,
    nth: Option<usize>,
    find: Option<&str>,
    doc_xml: &str,
) -> Result<MathSelector, String> {
    if let Some(idx) = index {
        if para.is_some() || nth.is_some() || find.is_some() {
            return Err("--index cannot be combined with --para, --nth, or --find".to_string());
        }
        return Ok(MathSelector::Index(idx));
    }
    if let Some(expr) = find {
        if nth.is_some() {
            return Err("--find cannot be combined with --nth".to_string());
        }
        let para_idx = if let Some(p_raw) = para {
            let idx = DocumentIndex::parse(doc_xml).map_err(|e| e.to_string())?;
            let psel = ParaSelector::from_flexible(p_raw).map_err(|e| e.to_string())?;
            Some(
                resolve_paragraph(&idx, &psel)
                    .map_err(|e| e.to_string())?
                    .index,
            )
        } else {
            None
        };
        return Ok(MathSelector::Find {
            expr: expr.to_string(),
            para_idx,
        });
    }
    if let Some(p_raw) = para {
        let idx = DocumentIndex::parse(doc_xml).map_err(|e| e.to_string())?;
        let psel = ParaSelector::from_flexible(p_raw).map_err(|e| e.to_string())?;
        let p = resolve_paragraph(&idx, &psel).map_err(|e| e.to_string())?;
        return Ok(MathSelector::ParaNth {
            para_idx: p.index,
            nth: nth.unwrap_or(0),
        });
    }
    if nth.is_some() {
        return Err("--nth requires --para <SELECTOR>".to_string());
    }
    Err("specify --index <N>, --para <SEL> [--nth <K>], or --find <EXPR>".to_string())
}

pub fn list_math_entries_with_scope(
    pkg: &DocxPackage,
    part: Option<&str>,
    scope_query: &ScopeQuery,
) -> Result<Vec<MathEntry>, String> {
    list_math_entries_with_scope_predecoded(pkg, part, scope_query, None)
}

pub fn list_math_entries_with_scope_predecoded(
    pkg: &DocxPackage,
    part: Option<&str>,
    scope_query: &ScopeQuery,
    predecoded_doc: Option<(&str, &DocumentIndex)>,
) -> Result<Vec<MathEntry>, String> {
    let part_path = resolve_part_path(part);
    let owned_xml: String;
    let (xml, pre_idx) = if part_path == "word/document.xml"
        && let Some((doc_xml, doc_idx)) = predecoded_doc
    {
        (doc_xml, Some(doc_idx))
    } else {
        owned_xml = pkg
            .read_part_string(&part_path)
            .map_err(|e| e.to_string())?;
        (owned_xml.as_str(), None)
    };
    let mut entries = list_math_spans(xml).map_err(|e| e.to_string())?;
    if !scope_query.is_empty() {
        let styles_xml = if pkg.has_part("word/styles.xml") {
            pkg.read_part_string("word/styles.xml").ok()
        } else {
            None
        };
        let owned_idx: DocumentIndex;
        let idx = match pre_idx {
            Some(cached_idx) => cached_idx,
            None => {
                owned_idx = if part_path == "word/document.xml" {
                    crate::commands::parse_doc_index_counted(xml)?
                } else {
                    DocumentIndex::parse(xml).map_err(|e| e.to_string())?
                };
                &owned_idx
            }
        };
        let allowed: HashSet<usize> = scope_query
            .resolve(xml, styles_xml.as_deref(), idx)
            .map_err(|e| e.to_string())?
            .into_iter()
            .collect();
        entries.retain(|e| e.para_idx.is_some_and(|p| allowed.contains(&p)));
    }
    Ok(entries)
}

pub fn cmd_math_list(
    path: &Path,
    part: Option<&str>,
    scope_query: &ScopeQuery,
    json_out: bool,
) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let entries = list_math_entries_with_scope(&pkg, part, scope_query)?;
    if json_out {
        let json = serde_json::to_string_pretty(&entries).map_err(|e| e.to_string())?;
        write_stdout_str(&format!("{json}\n")).map_err(|e| format!("stdout write error: {e}"))?;
    } else if entries.is_empty() {
        println!("No OMML math spans found.");
    } else {
        for entry in entries {
            let loc = entry
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "detached".to_string());
            let kind = if entry.is_display {
                "display"
            } else {
                "inline"
            };
            let rev = if entry.wrapped_in_revision {
                " [REV]"
            } else {
                ""
            };
            println!(
                "[m{} | {loc} | {kind}{rev}] {}",
                entry.index,
                escape_terminal_text(&entry.readable)
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_math_replace(
    input: &Path,
    output: Option<&Path>,
    part: Option<&str>,
    index: Option<usize>,
    para: Option<&str>,
    nth: Option<usize>,
    find: Option<&str>,
    new_latex: &str,
    display: bool,
    inline: bool,
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    if display && inline {
        return Err("--display and --inline are mutually exclusive".to_string());
    }
    let display_override = if display {
        Some(true)
    } else if inline {
        Some(false)
    } else {
        None
    };
    let part_path = resolve_part_path(part);
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let xml = pkg
        .read_part_string(&part_path)
        .map_err(|e| e.to_string())?;
    let selector = parse_math_selector(index, para, nth, find, &xml)?;
    let (updated, rep) =
        replace_math_span(&xml, &selector, new_latex, display_override, track, author)
            .map_err(|e| e.to_string())?;
    pkg.set_part_string(&part_path, &updated);
    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;
    let out = MathEditCliReport {
        report: rep,
        part: part_path,
        dry_run: save_rep.is_none(),
        destination: save_rep
            .as_ref()
            .map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json(&out, dest, dry_run, save_rep.as_ref())?;
    } else {
        let tag = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let tail = out
            .destination
            .as_deref()
            .map(|d| format!(" -> {d}"))
            .unwrap_or_default();
        println!(
            "{tag} Replaced math span m{} ({}): '{}' -> '{}'{}",
            out.report.index,
            out.part,
            out.report.old_readable,
            out.report.new_readable.as_deref().unwrap_or(""),
            tail
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_math_delete(
    input: &Path,
    output: Option<&Path>,
    part: Option<&str>,
    index: Option<usize>,
    para: Option<&str>,
    nth: Option<usize>,
    find: Option<&str>,
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let part_path = resolve_part_path(part);
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let xml = pkg
        .read_part_string(&part_path)
        .map_err(|e| e.to_string())?;
    let selector = parse_math_selector(index, para, nth, find, &xml)?;
    let (updated, rep) =
        delete_math_span(&xml, &selector, track, author).map_err(|e| e.to_string())?;
    pkg.set_part_string(&part_path, &updated);
    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;
    let out = MathEditCliReport {
        report: rep,
        part: part_path,
        dry_run: save_rep.is_none(),
        destination: save_rep
            .as_ref()
            .map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json(&out, dest, dry_run, save_rep.as_ref())?;
    } else {
        let tag = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let tail = out
            .destination
            .as_deref()
            .map(|d| format!(" -> {d}"))
            .unwrap_or_default();
        println!(
            "{tag} Deleted math span m{} ({}): '{}'{}",
            out.report.index, out.part, out.report.old_readable, tail
        );
    }
    Ok(())
}

impl NestedXlsxPackage for PkgStore<DocxPackage> {
    fn has_part(&self, name: &str) -> bool {
        self.0.has_part(name)
    }

    fn part_names(&self) -> Vec<String> {
        self.0.part_names()
    }

    fn read_part_string(&self, name: &str) -> Result<String, ReviewError> {
        self.0
            .read_part_string(name)
            .map_err(|e| ReviewError::Edit(e.to_string()))
    }

    fn set_part_string(&mut self, name: &str, content: &str) {
        self.0.set_part_string(name, content);
    }

    fn into_bytes(self: Box<Self>) -> Result<Vec<u8>, ReviewError> {
        self.0
            .save_to_bytes()
            .map(|(bytes, _, _)| bytes)
            .map_err(|e| ReviewError::Edit(e.to_string()))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ChartUpdateCliReport {
    #[serde(flatten)]
    pub report: ChartUpdateReport,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn apply_chart_list(pkg: &DocxPackage) -> Result<Vec<ChartSummary>, String> {
    list_charts(&PkgStore(pkg)).map_err(|e| e.to_string())
}

pub fn apply_chart_inspect(pkg: &DocxPackage, index_or_part: &str) -> Result<ChartInfo, String> {
    inspect_chart(&PkgStore(pkg), index_or_part).map_err(|e| e.to_string())
}

pub fn apply_chart_update(
    pkg: &mut DocxPackage,
    index_or_part: &str,
    spec: &ChartUpdateSpec,
) -> Result<ChartUpdateReport, String> {
    let mut store = PkgStore(pkg);
    update_chart_data(&mut store, index_or_part, spec, |bytes| {
        let nested = DocxPackage::from_bytes(bytes.to_vec())
            .map_err(|e| ReviewError::Edit(e.to_string()))?;
        Ok(Box::new(PkgStore(nested)))
    })
    .map_err(|e| e.to_string())
}

pub fn cmd_chart_list(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let charts = apply_chart_list(&pkg)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&charts).map_err(|e| e.to_string())?
        );
    } else if charts.is_empty() {
        println!(
            "No DrawingML charts found in {}.",
            escape_terminal_text(&path.display().to_string())
        );
    } else {
        for c in charts {
            let loc = c
                .para_index
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "detached".to_string());
            let title = c.title.as_deref().unwrap_or("(untitled)");
            let xlsx = c
                .embedded_xlsx
                .as_deref()
                .map(|x| format!(" | xlsx={x}"))
                .unwrap_or_default();
            println!(
                "[chart {}] {} | type={} | {} | series={} | title=\"{}\"{}",
                c.chart_index,
                escape_terminal_text(&c.part_path),
                escape_terminal_text(&c.chart_type),
                loc,
                c.series_count,
                escape_terminal_text(title),
                escape_terminal_text(&xlsx)
            );
        }
    }
    Ok(())
}

pub fn cmd_chart_inspect(path: &Path, index_or_part: &str, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let info = apply_chart_inspect(&pkg, index_or_part)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&info).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "Chart {}: {} (type={}, title={:?}, xlsx={:?})",
            info.chart_index,
            escape_terminal_text(&info.part_path),
            escape_terminal_text(&info.chart_type),
            info.title.as_deref().map(escape_terminal_text),
            info.embedded_xlsx.as_deref().map(escape_terminal_text)
        );
        for ax in &info.axes {
            println!(
                "  Axis {} (pos={:?}, title={:?})",
                escape_terminal_text(&ax.axis_type),
                ax.position.as_deref().map(escape_terminal_text),
                ax.title.as_deref().map(escape_terminal_text)
            );
        }
        for ser in &info.series {
            let safe_cats: Vec<String> = ser
                .categories
                .iter()
                .map(|c| escape_terminal_text(c).into_owned())
                .collect();
            println!(
                "  Series {} (name={:?}): cats={safe_cats:?} vals={:?}",
                ser.series_index,
                ser.name.as_deref().map(escape_terminal_text),
                ser.values
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_chart_update_data(
    input: &Path,
    output: Option<&Path>,
    index_or_part: &str,
    title: Option<String>,
    series: Option<usize>,
    series_name: Option<String>,
    values_csv: Option<&str>,
    categories_csv: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let values = values_csv
        .map(parse_csv_f64_values)
        .transpose()
        .map_err(|e| e.to_string())?;
    let categories = categories_csv
        .map(parse_csv_strings)
        .transpose()
        .map_err(|e| e.to_string())?;
    let spec = ChartUpdateSpec {
        title,
        series,
        series_name,
        values,
        categories,
    };

    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let report = apply_chart_update(&mut pkg, index_or_part, &spec)?;
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let sr = commit_package(&mut pkg, input, dest, false, commit)?;
    let cli_rep = ChartUpdateCliReport {
        report,
        dry_run,
        destination: sr.as_ref().map(|r| r.destination.display().to_string()),
    };

    if json_out {
        emit_write_json(&cli_rep, dest, dry_run, sr.as_ref())?;
    } else {
        let tag = if cli_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{tag} Updated chart {} ({}, series={}) | xlsx_cells_updated={}",
            cli_rep.report.chart_index,
            cli_rep.report.part_path,
            cli_rep.report.series_index,
            cli_rep.report.xlsx_cells_updated
        );
    }
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct SyncFieldsOptions {
    pub offline_cite_preview: bool,
    pub cite_style: Option<String>,
    pub styles_dir: Option<PathBuf>,
    pub disallow_direct_csl_file: bool,
    pub word_refresh: bool,
    pub zotero_refresh: bool,
    pub zotero_port: Option<u16>,
    pub update_fields_on_open: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncFieldsReport {
    pub settings_created: bool,
    pub settings_updated: bool,
    pub update_fields_enabled: bool,
    pub xref: XrefSyncReport,
    pub toc: TocSyncReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cite_style_used: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cite_preview: Option<SyncPreviewReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zotero_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zotero_running: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub word_refresh_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub word_refresh: Option<FieldSyncBridgeReport>,
    pub dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

fn pkg_has_update_fields_enabled(pkg: &DocxPackage) -> bool {
    if !pkg.has_part("word/settings.xml") {
        return false;
    }
    let Ok(settings_xml) = pkg.read_part_string("word/settings.xml") else {
        return false;
    };
    !wordx_review::lint::lint_settings_update_fields(&settings_xml, LintProfile::Academic)
        .is_empty()
}

fn ensure_sync_fields_settings(pkg: &mut DocxPackage) -> Result<(bool, bool), String> {
    if pkg.has_part("word/settings.xml") {
        let settings_xml = pkg
            .read_part_string("word/settings.xml")
            .map_err(|e| e.to_string())?;
        let updated = match ensure_update_fields(&settings_xml).map_err(|e| e.to_string())? {
            Some(new_xml) => {
                pkg.set_part_string("word/settings.xml", &new_xml);
                true
            }
            None => false,
        };
        ensure_settings_part_registered(pkg)?;
        Ok((false, updated))
    } else {
        pkg.set_part_string(
            "word/settings.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:updateFields w:val="true"/>"#,
                r#"</w:settings>"#,
            ),
        );
        ensure_settings_part_registered(pkg)?;
        Ok((true, true))
    }
}

fn resolve_sync_preview_style(
    pkg: &DocxPackage,
    explicit: Option<&str>,
    styles_dir: Option<&Path>,
    disallow_direct_csl_file: bool,
) -> Result<(PreviewCiteStyle, String), String> {
    let resolve_ref = |style_ref: &str| {
        if disallow_direct_csl_file {
            resolve_journal_style_slug_or_uri(style_ref, styles_dir)
        } else {
            resolve_journal_style(style_ref, styles_dir)
        }
    };
    if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(mode) = crate::cite_cmds::parse_preview_cite_style(raw) {
            return Ok((mode, format!("{mode:?}")));
        }
        let resolved = resolve_ref(raw).map_err(|e| e.to_string())?;
        return Ok((
            resolved.preview_style,
            format!("{:?}", resolved.preview_style),
        ));
    }

    if pkg.has_part("docProps/custom.xml")
        && let Ok(custom_xml) = pkg.read_part_string("docProps/custom.xml")
        && let Ok(Some(prefs)) = read_zotero_prefs(Some(&custom_xml))
        && let Some(style_uri) = prefs.style_id.as_deref()
    {
        if let Ok(resolved) = resolve_ref(style_uri) {
            return Ok((
                resolved.preview_style,
                format!("{:?}", resolved.preview_style),
            ));
        }
        let lower = style_uri.to_ascii_lowercase();
        let inferred =
            if (lower.contains("gb") && lower.contains("7714")) && lower.contains("author") {
                PreviewCiteStyle::Gbt7714AuthorYear
            } else if lower.contains("gb") && lower.contains("7714") {
                PreviewCiteStyle::Gbt7714Numeric
            } else if lower.contains("apa") {
                PreviewCiteStyle::Apa7
            } else if lower.contains("ieee") {
                PreviewCiteStyle::IeeeNumeric
            } else if lower.contains("author") || lower.contains("harvard") {
                PreviewCiteStyle::AuthorYear
            } else {
                PreviewCiteStyle::NatureNumeric
            };
        return Ok((inferred, format!("{inferred:?}")));
    }

    Ok((PreviewCiteStyle::NatureNumeric, "NatureNumeric".to_string()))
}

fn is_same_target_path(input: &Path, dest: &Path) -> bool {
    if input == dest {
        return true;
    }
    match (fs::canonicalize(input), fs::canonicalize(dest)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub fn apply_sync_fields_full(
    input: &Path,
    dest: &Path,
    opts: &SyncFieldsOptions,
    commit: CommitOptions,
) -> Result<SyncFieldsReport, String> {
    apply_sync_fields_full_with_bridge(input, dest, opts, commit, None)
}

fn apply_sync_fields_full_with_bridge(
    input: &Path,
    dest: &Path,
    opts: &SyncFieldsOptions,
    commit: CommitOptions,
    test_bridge: Option<&dyn WordBridge>,
) -> Result<SyncFieldsReport, String> {
    let dry_run = commit.dry_run;
    let in_place = is_same_target_path(input, dest);
    let coordinate_word = !dry_run && in_place && (commit.word_sync || opts.word_refresh);
    let need_live_bridge = coordinate_word || (!dry_run && opts.word_refresh);

    let owned_bridge = if need_live_bridge && test_bridge.is_none() {
        Some(select_bridge(true))
    } else {
        None
    };
    let bridge: Option<&dyn WordBridge> = test_bridge.or(owned_bridge.as_deref());

    // Save & close an already-open in-place doc before committing or running disk-based
    // live field sync, and defer reopening until after WordBridge::sync_fields finishes.
    let was_open = if coordinate_word && input.exists() {
        match bridge {
            Some(b) => b.save_and_close(dest).map_err(|e| e.to_string())?,
            None => false,
        }
    } else {
        false
    };

    let commit_for_save = CommitOptions {
        word_sync: false,
        ..commit
    };

    let inner = run_sync_fields_inner(input, dest, opts, commit_for_save, bridge);
    match inner {
        Ok((rep, reopen_target)) => {
            if was_open && let Some(b) = bridge {
                b.reopen(reopen_target.as_deref().unwrap_or(dest))
                    .map_err(|e| e.to_string())?;
            }
            Ok(rep)
        }
        Err(err) => {
            if was_open && let Some(b) = bridge {
                let _ = b.reopen(dest);
            }
            Err(err)
        }
    }
}

fn run_sync_fields_inner(
    input: &Path,
    dest: &Path,
    opts: &SyncFieldsOptions,
    commit: CommitOptions,
    bridge: Option<&dyn WordBridge>,
) -> Result<(SyncFieldsReport, Option<PathBuf>), String> {
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;

    let (settings_created, mut settings_updated) = if opts.update_fields_on_open {
        ensure_sync_fields_settings(&mut pkg)?
    } else {
        (false, false)
    };

    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let styles_xml = if pkg.has_part("word/styles.xml") {
        Some(
            pkg.read_part_string("word/styles.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let (after_xref, xref_rep) = sync_native_xrefs(&doc_xml).map_err(|e| e.to_string())?;
    let (after_toc, toc_rep) =
        sync_toc_fields(&after_xref, styles_xml.as_deref()).map_err(|e| e.to_string())?;
    if after_toc != doc_xml {
        pkg.set_part_string("word/document.xml", &after_toc);
    }

    let (cite_style_used, cite_preview) = if opts.offline_cite_preview {
        let (style_mode, style_label) = resolve_sync_preview_style(
            &pkg,
            opts.cite_style.as_deref(),
            opts.styles_dir.as_deref(),
            opts.disallow_direct_csl_file,
        )?;
        let rep = crate::cite_cmds::apply_cite_sync_preview_with_opts(&mut pkg, style_mode, true)?;
        (Some(style_label), Some(rep))
    } else {
        (None, None)
    };

    let mut update_fields_enabled = if opts.update_fields_on_open {
        true
    } else {
        pkg_has_update_fields_enabled(&pkg)
    };

    let save_rep = commit_package(&mut pkg, input, dest, false, commit.clone())?;
    let destination = save_rep
        .as_ref()
        .map(|sr| redact_home_path(&sr.destination.display().to_string()));
    let saved_dest_path = save_rep.as_ref().map(|sr| sr.destination.clone());

    let mut warnings = Vec::new();
    let (zotero_port, zotero_running) = if opts.zotero_refresh {
        let port = resolve_zotero_port(opts.zotero_port);
        match probe_zotero_connector(port) {
            Ok(()) => (Some(port), Some(true)),
            Err(e) => {
                warnings.push(redact_home_path(&format!(
                    "Zotero Desktop Connector unavailable on port {port}: {e}"
                )));
                (Some(port), Some(false))
            }
        }
    } else {
        (None, None)
    };

    let (word_refresh_status, word_refresh) = if opts.word_refresh {
        if dry_run {
            (Some("skipped_dry_run".to_string()), None)
        } else {
            let target_path = saved_dest_path.as_deref().unwrap_or(dest);
            let live_res = match bridge {
                Some(b) => b.sync_fields(target_path),
                None => select_bridge(true).sync_fields(target_path),
            };
            match live_res {
                Ok(mut rep) => {
                    rep.zotero_running = zotero_running;
                    if !opts.update_fields_on_open {
                        let mut post_pkg =
                            DocxPackage::open(target_path).map_err(|e| e.to_string())?;
                        if post_pkg.has_part("word/settings.xml") {
                            let sxml = post_pkg
                                .read_part_string("word/settings.xml")
                                .map_err(|e| e.to_string())?;
                            if let Some(cleaned) =
                                remove_update_fields(&sxml).map_err(|e| e.to_string())?
                            {
                                post_pkg.set_part_string("word/settings.xml", &cleaned);
                                commit_package(
                                    &mut post_pkg,
                                    target_path,
                                    target_path,
                                    false,
                                    CommitOptions {
                                        dry_run: false,
                                        word_sync: false,
                                        session_backup: false,
                                        expected_sha256: None,
                                        diff: false,
                                    },
                                )?;
                                settings_updated = true;
                            }
                        }
                        update_fields_enabled = pkg_has_update_fields_enabled(&post_pkg);
                    }
                    (Some("updated".to_string()), Some(rep))
                }
                Err(e) => {
                    let msg = if opts.update_fields_on_open {
                        format!(
                            "Live Word field refresh skipped/unavailable ({e}); offline updateFields=true remains set"
                        )
                    } else {
                        format!(
                            "Live Word field refresh skipped/unavailable ({e}); cached fields synced offline (quiet-open)"
                        )
                    };
                    warnings.push(redact_home_path(&msg));
                    (Some("unavailable_fallback".to_string()), None)
                }
            }
        }
    } else {
        (None, None)
    };

    Ok((
        SyncFieldsReport {
            settings_created,
            settings_updated,
            update_fields_enabled,
            xref: xref_rep,
            toc: toc_rep,
            cite_style_used,
            cite_preview,
            zotero_port,
            zotero_running,
            word_refresh_status,
            word_refresh,
            dry_run,
            destination,
            warnings,
        },
        saved_dest_path,
    ))
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_sync_fields(
    input: &Path,
    output: Option<&Path>,
    offline_cite_preview: bool,
    cite_style: Option<&str>,
    word_refresh: bool,
    zotero_refresh: bool,
    zotero_port: Option<u16>,
    update_fields_on_open: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let sha256_before = if dest.exists() {
        sha256_file_hex(dest).ok()
    } else {
        None
    };
    let opts = SyncFieldsOptions {
        offline_cite_preview,
        cite_style: cite_style.map(ToString::to_string),
        word_refresh,
        zotero_refresh,
        zotero_port,
        update_fields_on_open,
        ..Default::default()
    };
    let rep = apply_sync_fields_full(input, dest, &opts, commit)?;
    let sha256_after = if rep.dry_run {
        None
    } else {
        sha256_file_hex(dest).ok()
    };

    if json_out {
        emit_write_json_with_hashes(
            &rep,
            &WriteHashes {
                sha256_before,
                sha256_after,
            },
        )?;
    } else {
        let tag = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let open_mode = if rep.update_fields_enabled {
            "updateFields=true"
        } else {
            "quiet-open"
        };
        println!(
            "{tag} Fields synced ({open_mode}, settings_created={}, seq={}, ref={}, pageref={}, toc_fields={}, toc_entries={}{})",
            rep.settings_created,
            rep.xref.seq_updated,
            rep.xref.ref_updated,
            rep.xref.pageref_updated,
            rep.toc.toc_fields_updated,
            rep.toc.entries_populated,
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {}", escape_terminal_text(d)))
                .unwrap_or_default()
        );
        if let Some(ref cp) = rep.cite_preview {
            println!(
                "  Offline cite preview ({}): {}/{} fields, bib={}",
                escape_terminal_text(rep.cite_style_used.as_deref().unwrap_or("NatureNumeric")),
                cp.fields_updated,
                cp.fields_scanned,
                cp.bib_entries_updated
            );
        }
        if let Some(running) = rep.zotero_running {
            println!(
                "  Zotero Desktop (port {}): {}",
                rep.zotero_port.unwrap_or(23119),
                if running { "running" } else { "offline" }
            );
        }
        if let Some(ref wr) = rep.word_refresh {
            println!(
                "  Live Word refresh ({}): stories={}, fields={}",
                escape_terminal_text(&wr.updated_via),
                wr.stories_updated,
                wr.fields_updated
            );
        } else if let Some(ref st) = rep.word_refresh_status {
            println!("  Live Word refresh status: {}", escape_terminal_text(st));
        }
        for w in &rep.warnings {
            println!("  [WARNING] {}", escape_terminal_text(w));
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct SyncFrontMatterTargetReport {
    pub target: String,
    pub dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    pub sha256_before: Option<String>,
    pub sha256_after: Option<String>,
    pub report: FrontMatterSyncReport,
}

#[derive(Debug, Serialize)]
pub struct SyncFrontMatterCliReport {
    pub source: String,
    pub paragraphs: usize,
    pub check_only: bool,
    pub dry_run: bool,
    pub all_in_sync: bool,
    pub targets: Vec<SyncFrontMatterTargetReport>,
}

struct StagedFrontMatterTarget {
    tgt_path: PathBuf,
    dest_path: PathBuf,
    pre_sha: Option<String>,
    pkg: DocxPackage,
    report: FrontMatterSyncReport,
    should_commit: bool,
}

pub fn apply_sync_frontmatter(
    source: &Path,
    targets: &[PathBuf],
    paragraphs: Option<usize>,
    check_only: bool,
    commit: CommitOptions,
) -> Result<SyncFrontMatterCliReport, String> {
    apply_sync_frontmatter_with_output_dir(source, targets, paragraphs, check_only, None, commit)
}

pub fn apply_sync_frontmatter_with_output_dir(
    source: &Path,
    targets: &[PathBuf],
    paragraphs: Option<usize>,
    check_only: bool,
    output_dir: Option<&Path>,
    commit: CommitOptions,
) -> Result<SyncFrontMatterCliReport, String> {
    if targets.is_empty() {
        return Err("specify at least one target .docx file".to_string());
    }
    if targets.len() > 1 && commit.expected_sha256.is_some() {
        return Err("--if-match can only be used when syncing a single target file".to_string());
    }
    if let Some(out_dir) = output_dir
        && out_dir.exists()
        && !out_dir.is_dir()
    {
        return Err(format!(
            "--output-dir '{}' exists and is not a directory",
            redact_home_path(&out_dir.display().to_string())
        ));
    }

    let src_pkg = DocxPackage::open(source).map_err(|e| e.to_string())?;
    let src_xml = src_pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let max_paras = paragraphs.unwrap_or(12);
    let fm_opts = FrontMatterSyncOptions {
        max_paras,
        check_only,
    };

    // Stage every target (open, compute, validate) before any write.
    let mut staged = Vec::with_capacity(targets.len());
    let mut seen_dest_names: HashSet<String> = HashSet::new();
    let mut all_in_sync = true;
    for tgt_path in targets {
        let dest_path = if let Some(out_dir) = output_dir {
            let file_name = tgt_path.file_name().ok_or_else(|| {
                format!(
                    "target '{}' has no filename for --output-dir",
                    redact_home_path(&tgt_path.display().to_string())
                )
            })?;
            let key = file_name.to_string_lossy().to_ascii_lowercase();
            if !seen_dest_names.insert(key) {
                return Err(format!(
                    "duplicate target filename '{}' cannot be written into --output-dir",
                    file_name.to_string_lossy()
                ));
            }
            out_dir.join(file_name)
        } else {
            tgt_path.clone()
        };

        let pre_sha = if tgt_path.exists() {
            sha256_file_hex(tgt_path).ok()
        } else {
            None
        };
        let mut tgt_pkg = DocxPackage::open(tgt_path)
            .map_err(|e| format!("{}: {e}", redact_home_path(&tgt_path.display().to_string())))?;
        let tgt_xml = tgt_pkg
            .read_part_string("word/document.xml")
            .map_err(|e| format!("{}: {e}", redact_home_path(&tgt_path.display().to_string())))?;
        let (updated_xml, rep) = sync_front_matter_paragraphs(&src_xml, &tgt_xml, &fm_opts)
            .map_err(|e| format!("{}: {e}", redact_home_path(&tgt_path.display().to_string())))?;
        if !rep.in_sync {
            all_in_sync = false;
        }
        let changed = !check_only
            && (rep.updated_count > 0 || rep.inserted_count > 0 || rep.removed_count > 0);
        if changed {
            let idx = DocumentIndex::parse(&updated_xml).map_err(|e| {
                format!(
                    "pre-write gate blocked save for {}: word/document.xml: {e}",
                    redact_home_path(&tgt_path.display().to_string())
                )
            })?;
            if !idx.ignorable_ok {
                return Err(format!(
                    "pre-write gate blocked save for {}: missing mc:Ignorable namespaces {:?}",
                    redact_home_path(&tgt_path.display().to_string()),
                    idx.missing_ignorable_prefixes
                ));
            }
            let cite_rep = validate_citations(&updated_xml, &idx);
            if !cite_rep.is_ok() {
                return Err(format!(
                    "pre-write gate blocked save for {}: {} corrupted citation field(s) (first: {})",
                    redact_home_path(&tgt_path.display().to_string()),
                    cite_rep.errors.len(),
                    cite_rep.errors[0].message
                ));
            }
            tgt_pkg.set_part_string("word/document.xml", &updated_xml);
        }
        let should_commit =
            !check_only && (changed || output_dir.is_some() || commit.expected_sha256.is_some());
        staged.push(StagedFrontMatterTarget {
            tgt_path: tgt_path.clone(),
            dest_path,
            pre_sha,
            pkg: tgt_pkg,
            report: rep,
            should_commit,
        });
    }

    // Commit the validated targets.
    if let Some(out_dir) = output_dir
        && !check_only
        && !commit.dry_run
    {
        fs::create_dir_all(out_dir).map_err(|e| {
            format!(
                "failed to create output directory '{}': {e}",
                redact_home_path(&out_dir.display().to_string())
            )
        })?;
    }

    let mut results = Vec::with_capacity(staged.len());
    for mut item in staged {
        let save_rep = if item.should_commit {
            commit_package(
                &mut item.pkg,
                &item.tgt_path,
                &item.dest_path,
                false,
                commit.clone(),
            )?
        } else {
            None
        };
        let sha256_before = save_rep
            .as_ref()
            .and_then(|r| r.sha256_before.clone())
            .or_else(|| item.pre_sha.clone());
        let sha256_after = if commit.dry_run || check_only {
            None
        } else if let Some(ref sr) = save_rep {
            Some(sr.sha256_after.clone())
        } else {
            item.pre_sha
        };
        results.push(SyncFrontMatterTargetReport {
            target: redact_home_path(&item.tgt_path.display().to_string()),
            dry_run: commit.dry_run || check_only,
            destination: save_rep.map(|r| redact_home_path(&r.destination.display().to_string())),
            sha256_before,
            sha256_after,
            report: item.report,
        });
    }

    Ok(SyncFrontMatterCliReport {
        source: redact_home_path(&source.display().to_string()),
        paragraphs: max_paras,
        check_only,
        dry_run: commit.dry_run,
        all_in_sync,
        targets: results,
    })
}

/// Typed error returned by [`cmd_sync_frontmatter`] so parity-check failures map directly to
/// [`crate::commands::EXIT_VALIDATION_OR_LINT_FAIL`] without string-prefix matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncFrontmatterError {
    ParityCheckFailed { diverged: usize, total: usize },
    Runtime(String),
}

impl SyncFrontmatterError {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::ParityCheckFailed { .. } => crate::commands::EXIT_VALIDATION_OR_LINT_FAIL,
            Self::Runtime(msg) => crate::commands::classify_error_exit_code(msg),
        }
    }
}

impl std::fmt::Display for SyncFrontmatterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ParityCheckFailed { diverged, total } => write!(
                f,
                "front-matter parity check failed: {diverged} of {total} target(s) out of sync with source"
            ),
            Self::Runtime(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for SyncFrontmatterError {}

impl From<String> for SyncFrontmatterError {
    fn from(msg: String) -> Self {
        Self::Runtime(msg)
    }
}

pub fn cmd_sync_frontmatter(
    source: &Path,
    targets: &[PathBuf],
    paragraphs: Option<usize>,
    check_only: bool,
    output_dir: Option<&Path>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), SyncFrontmatterError> {
    let rep = apply_sync_frontmatter_with_output_dir(
        source, targets, paragraphs, check_only, output_dir, commit,
    )?;
    if json_out {
        if rep.check_only {
            println!(
                "{}",
                serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
            );
        } else {
            let hashes = if rep.targets.len() == 1 {
                WriteHashes {
                    sha256_before: rep.targets[0].sha256_before.clone(),
                    sha256_after: rep.targets[0].sha256_after.clone(),
                }
            } else {
                WriteHashes {
                    sha256_before: None,
                    sha256_after: None,
                }
            };
            emit_write_json_with_hashes(&rep, &hashes)?;
        }
    } else {
        let tag = if rep.check_only {
            "[CHECK]"
        } else if rep.dry_run {
            "[DRY-RUN]"
        } else {
            "[OK]"
        };
        println!(
            "{tag} Front-matter sync from {} ({} target(s), all_in_sync={})",
            rep.source,
            rep.targets.len(),
            rep.all_in_sync
        );
        for t in &rep.targets {
            println!(
                "  {}: in_sync={}, updated={}, inserted={}, removed={}{}",
                t.target,
                t.report.in_sync,
                t.report.updated_count,
                t.report.inserted_count,
                t.report.removed_count,
                t.destination
                    .as_deref()
                    .map(|d| format!(" -> {d}"))
                    .unwrap_or_default()
            );
            for d in &t.report.diffs {
                println!(
                    "    - {:?} [{}]: {}",
                    d.role,
                    escape_terminal_text(&d.action),
                    escape_terminal_text(&d.source_text)
                );
            }
        }
    }
    if rep.check_only && !rep.all_in_sync {
        let diverged = rep.targets.iter().filter(|t| !t.report.in_sync).count();
        return Err(SyncFrontmatterError::ParityCheckFailed {
            diverged,
            total: rep.targets.len(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_prunes_unused_media_rels_and_fixes_duplicate_docpr_ids() {
        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/media/unused.png" ContentType="image/png"/></Types>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Fig 1"/><a:blip r:embed="rId1"/></wp:inline></w:drawing></w:r></w:p>"#,
                r#"<w:p><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Fig 2"/><a:blip r:embed="rId1"/></wp:inline></w:drawing></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.set_part_string(
            "word/header1.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"><w:p><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Logo"/></wp:inline></w:drawing></w:r></w:p></w:hdr>"#,
            ),
        );
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/live.png"/>"#,
                r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/unused.png"/>"#,
                r#"</Relationships>"#,
            ),
        );
        pkg.set_part_bytes("word/media/live.png", vec![1u8; 64]);
        pkg.set_part_bytes("word/media/unused.png", vec![2u8; 256]);
        pkg.set_part_bytes("word/media/unlinked.png", vec![3u8; 128]);

        let (initial_bytes, _, _) = pkg.save_to_bytes().unwrap();
        let mut reopened = DocxPackage::from_bytes(initial_bytes).unwrap();

        let rep = apply_sanitize_with_opts(&mut reopened, None, false, true, true).unwrap();
        assert_eq!(
            rep.pruned_media_parts,
            vec![
                "word/media/unlinked.png".to_string(),
                "word/media/unused.png".to_string(),
            ]
        );
        assert_eq!(rep.pruned_media_bytes, 384);
        assert_eq!(rep.pruned_rels, 1);
        assert_eq!(rep.docpr_ids_reassigned, 2);

        let (final_bytes, _, _) = reopened.save_to_bytes().unwrap();
        let after = DocxPackage::from_bytes(final_bytes).unwrap();
        assert!(after.has_part("word/media/live.png"));
        assert!(!after.has_part("word/media/unused.png"));
        assert!(!after.has_part("word/media/unlinked.png"));

        let rels_after = after
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        assert!(rels_after.contains(r#"Id="rId1""#));
        assert!(!rels_after.contains(r#"Id="rId2""#));

        let ct_after = after.read_part_string("[Content_Types].xml").unwrap();
        assert!(!ct_after.contains("/word/media/unused.png"));

        let docpr_parts = collect_docpr_candidate_parts(&after).unwrap();
        let refs: Vec<(&str, &str)> = docpr_parts
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert!(
            wordx_review::find_duplicate_docpr_ids(&refs)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn sanitize_security_strips_macros_templates_tracking_links_and_validates_clean() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_doc_sec");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("threat.docx");

        crate::commands::apply_new(&path, "blank", "a4", Some("Sec"), Some("Tester"), false)
            .unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        let ct = pkg.read_part_string("[Content_Types].xml").unwrap().replace(
            "</Types>",
            r#"  <Override PartName="/word/settings.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml"/>
  <Override PartName="/word/vbaProject.bin" ContentType="application/vnd.ms-office.vbaProject"/>
</Types>"#,
        );
        pkg.set_part_string("[Content_Types].xml", &ct);
        pkg.set_part_string(
            "word/settings.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:attachedTemplate r:id="rId1"/></w:settings>"#,
        );
        pkg.set_part_string(
            "word/_rels/settings.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/attachedTemplate" Target="https://evil.example/evil.dotm" TargetMode="External"/></Relationships>"#,
        );
        let rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap()
            .replace(
                "</Relationships>",
                r#"  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="javascript:alert(1)" TargetMode="External"/>
  <Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="https://tracker.example/beacon.png" TargetMode="External"/>
  <Relationship Id="rId5" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/vbaProject" Target="vbaProject.bin"/>
</Relationships>"#,
            );
        pkg.set_part_string("word/_rels/document.xml.rels", &rels);
        pkg.set_part_bytes("word/vbaProject.bin", vec![0xDE, 0xAD, 0xBE, 0xEF]);
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">"#,
                r#"<w:body><w:p><w:hyperlink r:id="rId3"><w:r><w:t>Safe Label</w:t></w:r></w:hyperlink><w:r><a:blip r:link="rId4"/></w:r></w:p><w:sectPr/></w:body></w:document>"#
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        let val_before = crate::commands::build_validate_report(&path).unwrap();
        assert!(!val_before.ok);
        assert!(!val_before.security_audit.is_clean);
        assert_eq!(val_before.security_audit.dangerous_rel_uris, 1);
        assert_eq!(val_before.security_audit.external_templates, 1);
        assert_eq!(val_before.security_audit.external_tracking_links, 1);
        assert!(val_before.security_audit.macro_or_activex_parts >= 2);

        cmd_sanitize(
            &path,
            None,
            false,
            None,
            false,
            false,
            false,
            true,
            true,
            true,
            false,
            false,
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let val_after = crate::commands::build_validate_report(&path).unwrap();
        assert!(
            val_after.ok,
            "expected clean validate after security sanitize: errors={:?}, security={:?}",
            val_after.part_errors, val_after.security_audit
        );
        assert!(val_after.security_audit.is_clean);
    }

    #[test]
    fn link_add_and_sanitize_enforce_uri_scheme_allowlist() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_uri_allowlist");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("links.docx");
        let out_path = dir.join("sanitized.docx");

        crate::commands::apply_new(&path, "blank", "a4", None, None, true).unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
                r#"<w:body><w:p><w:r><w:t>AlphaMarker</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        let add_err = cmd_link_add(
            &path,
            None,
            None,
            Some("AlphaMarker"),
            "AlphaMarker",
            "search-ms:query=uri-denylist-marker",
            CommitOptions::default(),
            false,
        )
        .unwrap_err();
        assert!(
            add_err.to_string().contains("search-ms:"),
            "unexpected error: {add_err}"
        );

        let mut pkg = DocxPackage::open(&path).unwrap();
        let rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap()
            .replace(
                "</Relationships>",
                concat!(
                    r#"  <Relationship Id="rId9" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="search-ms:query=uri-denylist-marker" TargetMode="External"/>"#,
                    "\n",
                    r#"  <Relationship Id="rId10" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="../relative/path.html" TargetMode="External"/>"#,
                    "\n",
                    r#"  <Relationship Id="rId11" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="appendix.pdf" TargetMode="External"/>"#,
                    "\n",
                    r##"  <Relationship Id="rId12" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="#bookmark" TargetMode="External"/>"##,
                    "\n</Relationships>",
                ),
            );
        pkg.set_part_string("word/_rels/document.xml.rels", &rels);
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
                r#"<w:body><w:p>"#,
                r#"<w:hyperlink r:id="rId9"><w:r><w:t>AlphaMarker</w:t></w:r></w:hyperlink>"#,
                r#"<w:hyperlink r:id="rId10"><w:r><w:t>Relative</w:t></w:r></w:hyperlink>"#,
                r#"<w:hyperlink r:id="rId11"><w:r><w:t>Appendix</w:t></w:r></w:hyperlink>"#,
                r#"<w:hyperlink r:id="rId12"><w:r><w:t>Bookmark</w:t></w:r></w:hyperlink>"#,
                r#"</w:p><w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        let before = crate::commands::build_validate_report(&path).unwrap();
        assert!(!before.security_audit.is_clean);
        assert_eq!(before.security_audit.dangerous_rel_uris, 1);

        cmd_sanitize(
            &path,
            Some(&out_path),
            false,
            None,
            false,
            false,
            false,
            false,
            false,
            true,
            false,
            false,
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let after = crate::commands::build_validate_report(&out_path).unwrap();
        assert!(after.ok);
        assert!(after.security_audit.is_clean);
        assert_eq!(after.security_audit.dangerous_rel_uris, 0);
        let after_pkg = DocxPackage::open(&out_path).unwrap();
        let after_rels = after_pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        assert!(!after_rels.contains("search-ms:"));
        assert!(after_rels.contains("../relative/path.html"));
        assert!(after_rels.contains("appendix.pdf"));
        assert!(after_rels.contains("#bookmark"));
    }

    #[test]
    fn footnote_convert_and_props_roundtrip_passes_validate() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_fn_conv");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("notes.docx");

        crate::commands::apply_new(&path, "blank", "a4", None, None, true).unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        apply_footnote_add(&mut pkg, Some("p0"), None, None, "Body footnote 1", false).unwrap();
        apply_footnote_add(&mut pkg, Some("p0"), None, None, "Body footnote 2", false).unwrap();

        let conv = apply_footnote_convert(&mut pkg, Some(1), false, "endnote").unwrap();
        assert_eq!(conv.converted.len(), 1);
        assert_eq!(conv.converted[0].new_id, 1);

        // Strip settings.xml to also verify clean settings registration from scratch.
        pkg.remove_part("word/settings.xml");
        let props_res = apply_footnote_props(
            &mut pkg,
            "footnote",
            None,
            Some("each-sect"),
            Some("lowerRoman"),
            Some(1),
        )
        .unwrap();
        assert_eq!(props_res.target, "word/settings.xml");

        let sec_props = apply_footnote_props(
            &mut pkg,
            "endnote",
            Some(0),
            Some("each-sect"),
            Some("decimal"),
            Some(1),
        )
        .unwrap();
        assert_eq!(sec_props.target, "section:0");

        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();
        let val = crate::commands::build_validate_report(&path).unwrap();
        assert!(val.ok, "validation errors: {:?}", val.part_errors);
    }

    #[test]
    fn meta_get_set_preserves_zotero_prefs_and_style_import_passes_validate() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_doc_meta_style");
        let dir = _dir_guard.path().to_path_buf();
        let target_path = dir.join("target.docx");
        let ref_path = dir.join("ref.docx");

        crate::commands::apply_new(
            &target_path,
            "blank",
            "a4",
            Some("Old Title"),
            Some("Old Author"),
            false,
        )
        .unwrap();
        crate::commands::apply_new(
            &ref_path,
            "nature",
            "a4",
            Some("Ref"),
            Some("Ref Author"),
            false,
        )
        .unwrap();

        let mut pkg = DocxPackage::open(&target_path).unwrap();
        let zot_pref = r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="ZOTERO_PREF_1"><vt:lpwstr>ZOTERO_PAYLOAD</vt:lpwstr></property>"#;
        pkg.set_part_string(
            "docProps/custom.xml",
            &format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">{zot_pref}</Properties>"#
            ),
        );
        commit_package(
            &mut pkg,
            &target_path,
            &target_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        let mut ref_pkg = DocxPackage::open(&ref_path).unwrap();
        ref_pkg.set_part_string(
            "word/styles.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:style w:type="paragraph" w:styleId="BaseNote"><w:name w:val="BaseNote"/></w:style>"#,
                r#"<w:style w:type="paragraph" w:styleId="RefHeading"><w:name w:val="Ref Heading"/><w:basedOn w:val="BaseNote"/></w:style>"#,
                r#"</w:styles>"#,
            ),
        );
        ref_pkg.set_part_string(
            "word/theme/theme1.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="NatureTheme"><a:themeElements/></a:theme>"#,
        );
        commit_package(
            &mut ref_pkg,
            &ref_path,
            &ref_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        cmd_meta_set(
            &target_path,
            None,
            MetaSetSpec {
                title: Some("New Manuscript".to_string()),
                company: Some("Research Lab".to_string()),
                custom: vec![("Journal".to_string(), "Nature".to_string())],
                ..Default::default()
            },
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let opened = DocxPackage::open(&target_path).unwrap();
        let meta = apply_meta_get(&opened).unwrap();
        assert_eq!(meta.core_app.title.as_deref(), Some("New Manuscript"));
        assert_eq!(meta.core_app.company.as_deref(), Some("Research Lab"));
        assert_eq!(
            meta.custom.get("Journal").map(String::as_str),
            Some("Nature")
        );
        assert_eq!(meta.zotero_pref_count, 1);
        assert!(
            opened
                .read_part_string("docProps/custom.xml")
                .unwrap()
                .contains(zot_pref)
        );

        cmd_style_import(
            &target_path,
            None,
            &ref_path,
            &["RefHeading".to_string()],
            true,
            false,
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let after = DocxPackage::open(&target_path).unwrap();
        let styles = after.read_part_string("word/styles.xml").unwrap();
        assert!(styles.contains(r#"w:styleId="RefHeading""#));
        assert!(styles.contains(r#"w:styleId="BaseNote""#));
        assert!(after.has_part("word/theme/theme1.xml"));
        let val = crate::commands::build_validate_report(&target_path).unwrap();
        assert!(val.ok, "validation errors: {:?}", val.part_errors);
    }

    #[test]
    fn split_by_heading1_section_and_ranges_validate_prune_media_preserve_zotero_and_dry_run() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_split_cli_test");
        let dir = _dir_guard.path().to_path_buf();

        let src_path = dir.join("manuscript.docx");
        crate::commands::apply_new(
            &src_path,
            "nature",
            "a4",
            Some("Paper"),
            Some("Author"),
            false,
        )
        .unwrap();
        let mut pkg = DocxPackage::open(&src_path).unwrap();
        pkg.set_part_bytes("word/media/img1.png", {
            let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
            b.resize(128, 0);
            b
        });
        pkg.set_part_bytes("word/media/img2.png", {
            let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
            b.resize(256, 0);
            b
        });
        pkg.set_part_string(
            "docProps/custom.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes"><property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="ZOTERO_PREF_1"><vt:lpwstr>zotero-state</vt:lpwstr></property></Properties>"#,
        );
        let ct = pkg.read_part_string("[Content_Types].xml").unwrap();
        if !ct.contains(r#"Extension="png""#) {
            let updated_ct = ct.replace(
                "</Types>",
                r#"<Default Extension="png" ContentType="image/png"/></Types>"#,
            );
            pkg.set_part_string("[Content_Types].xml", &updated_ct);
        }
        let rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        let updated_rels = rels.replace(
            "</Relationships>",
            r#"<Relationship Id="rId90" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/img1.png"/><Relationship Id="rId91" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/img2.png"/></Relationships>"#,
        );
        pkg.set_part_string("word/_rels/document.xml.rels", &updated_rels);
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" mc:Ignorable="w14" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
                r#"<w:body>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Introduction</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Fig 1</w:t></w:r><w:r><w:drawing><a:blip xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" r:embed="rId90"/></w:drawing></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Results</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Fig 2</w:t></w:r><w:r><w:drawing><a:blip xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" r:embed="rId91"/></w:drawing></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="12240" w:h="15840"/></w:sectPr>"#,
                r#"</w:body></w:document>"#,
            ),
        );
        commit_package(
            &mut pkg,
            &src_path,
            &src_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        // Dry-run must write zero files.
        let dry_dir = dir.join("dry_out");
        let dry_rep = apply_split_and_write(
            &src_path,
            &pkg,
            &dry_dir,
            Some("heading1"),
            None,
            Some("ch"),
            false,
            true,
            None,
        )
        .unwrap();
        assert_eq!(dry_rep.report.chunks_created, 2);
        assert!(!dry_dir.exists());

        // Real heading1 split: both outputs must pass validate with 0 unused media and preserve ZOTERO_PREF_1.
        let out_h1 = dir.join("out_h1");
        let rep_h1 = apply_split_and_write(
            &src_path,
            &pkg,
            &out_h1,
            Some("heading1"),
            None,
            Some("ch"),
            false,
            false,
            None,
        )
        .unwrap();
        assert_eq!(rep_h1.output_files.len(), 2);
        for (idx, p_str) in rep_h1.output_files.iter().enumerate() {
            let p = Path::new(p_str);
            assert!(p.exists());
            let val = crate::commands::build_validate_report(p).unwrap();
            assert!(val.ok, "slice {idx} failed validate: {:?}", val.part_errors);
            assert_eq!(val.unused_media_count, 0, "slice {idx} left unused media");
            let slice_pkg = DocxPackage::open(p).unwrap();
            assert!(
                slice_pkg
                    .read_part_string("docProps/custom.xml")
                    .unwrap()
                    .contains("ZOTERO_PREF_1")
            );
        }

        // Section split produces 2 slices; ranges split extracts exact requested bounds.
        let out_sec = dir.join("out_sec");
        let rep_sec = apply_split_and_write(
            &src_path,
            &pkg,
            &out_sec,
            Some("section"),
            None,
            Some("sec"),
            false,
            false,
            None,
        )
        .unwrap();
        assert_eq!(rep_sec.report.chunks_created, 2);
        assert!(
            crate::commands::build_validate_report(Path::new(&rep_sec.output_files[0]))
                .unwrap()
                .ok
        );

        // Case-insensitive & whitespace-trimmed --if-match must succeed; wrong hash must fail cleanly.
        let src_sha = sha256_file_hex(&src_path).unwrap();
        let upper_padded = format!("  {}  ", src_sha.to_ascii_uppercase());
        let out_if_match_ok = dir.join("out_if_match_ok");
        let rep_ok = apply_split_and_write(
            &src_path,
            &pkg,
            &out_if_match_ok,
            Some("section"),
            None,
            Some("ok"),
            false,
            false,
            Some(&upper_padded),
        )
        .unwrap();
        assert_eq!(rep_ok.report.chunks_created, 2);
        assert!(out_if_match_ok.exists());

        let out_if_match_bad = dir.join("out_if_match_bad");
        let bad_sha = "0".repeat(64);
        let err = apply_split_and_write(
            &src_path,
            &pkg,
            &out_if_match_bad,
            Some("section"),
            None,
            Some("bad"),
            false,
            false,
            Some(&bad_sha),
        )
        .unwrap_err();
        assert!(err.contains("CONFLICT_SHA256"), "unexpected error: {err}");
        assert!(!out_if_match_bad.exists());
    }

    #[test]
    fn math_insert_numbered_and_suppress_line_numbers_roundtrip_passes_validate() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_math_num");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("eq.docx");
        crate::commands::apply_new(&path, "nature", "a4", Some("Eq"), Some("Author"), false)
            .unwrap();

        let mut pkg = DocxPackage::open(&path).unwrap();
        let r1 = apply_math_insert_numbered(
            &mut pkg,
            Some("p0"),
            None,
            r"x_i",
            Some("1"),
            Some("tabs"),
            false,
        )
        .unwrap();
        assert_eq!(r1.label, "(1)");
        let r2 = apply_math_insert_numbered(
            &mut pkg,
            Some("p1"),
            None,
            r"\alpha_{k}",
            None,
            Some("table"),
            true,
        )
        .unwrap();
        assert!(r2.seq);
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        crate::format_cmds::cmd_format_para(
            &path,
            None,
            false,
            false,
            None,
            Some("p1"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(true),
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let val = crate::commands::build_validate_report(&path).unwrap();
        assert!(val.ok, "validate failed: {:?}", val.part_errors);
        let after = DocxPackage::open(&path).unwrap();
        assert!(
            after
                .read_part_string("word/settings.xml")
                .unwrap()
                .contains(r#"<w:updateFields w:val="true"/>"#)
        );
        let doc_xml = after.read_part_string("word/document.xml").unwrap();
        assert!(doc_xml.contains(r#"<w:suppressLineNumbers w:val="1"/>"#));
    }

    #[test]
    fn chart_list_inspect_and_update_data_syncs_real_embedded_xlsx_and_validates() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_chart_cli_test");
        let dir = _dir_guard.path().to_path_buf();

        let doc_path = dir.join("with_chart.docx");
        crate::commands::apply_new(
            &doc_path,
            "blank",
            "a4",
            Some("Charts"),
            Some("Author"),
            false,
        )
        .unwrap();

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut xlsx_pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        xlsx_pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#,
        );
        xlsx_pkg.set_part_string(
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        );
        xlsx_pkg.set_part_string(
            "xl/workbook.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        );
        xlsx_pkg.set_part_string(
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        );
        xlsx_pkg.set_part_string(
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="B1" t="s"><v>0</v></c></row><row r="2"><c r="A2" t="s"><v>1</v></c><c r="B2"><v>10</v></c></row><row r="3"><c r="A3" t="s"><v>2</v></c><c r="B3"><v>20</v></c></row></sheetData></worksheet>"#,
        );
        let (xlsx_bytes, _, _) = xlsx_pkg.save_to_bytes().unwrap();

        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        let ct = pkg.read_part_string("[Content_Types].xml").unwrap();
        let updated_ct = ct.replace(
            "</Types>",
            concat!(
                r#"<Default Extension="xlsx" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"/>"#,
                r#"<Override PartName="/word/charts/chart1.xml" ContentType="application/vnd.openxmlformats-officedocument.drawingml.chart+xml"/>"#,
                r#"</Types>"#,
            ),
        );
        pkg.set_part_string("[Content_Types].xml", &updated_ct);

        let doc_rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            &doc_rels.replace(
                "</Relationships>",
                r#"<Relationship Id="rId90" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart" Target="charts/chart1.xml"/></Relationships>"#,
            ),
        );
        pkg.set_part_string(
            "word/charts/_rels/chart1.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/package" Target="../embeddings/Microsoft_Excel_Worksheet1.xlsx"/></Relationships>"#,
        );
        pkg.set_part_bytes(
            "word/embeddings/Microsoft_Excel_Worksheet1.xlsx",
            xlsx_bytes,
        );
        pkg.set_part_string(
            "word/charts/chart1.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
                r#"<c:chart><c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Init</a:t></a:r></a:p></c:rich></c:tx><c:overlay val="0"/></c:title>"#,
                r#"<c:plotArea><c:barChart><c:barDir val="col"/><c:grouping val="clustered"/><c:ser><c:idx val="0"/><c:order val="0"/>"#,
                r#"<c:tx><c:strRef><c:f>Sheet1!$B$1</c:f><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>S1</c:v></c:pt></c:strCache></c:strRef></c:tx>"#,
                r#"<c:cat><c:strRef><c:f>Sheet1!$A$2:$A$3</c:f><c:strCache><c:ptCount val="2"/><c:pt idx="0"><c:v>Q1</c:v></c:pt><c:pt idx="1"><c:v>Q2</c:v></c:pt></c:strCache></c:strRef></c:cat>"#,
                r#"<c:val><c:numRef><c:f>Sheet1!$B$2:$B$3</c:f><c:numCache><c:ptCount val="2"/><c:pt idx="0"><c:v>10</c:v></c:pt><c:pt idx="1"><c:v>20</c:v></c:pt></c:numCache></c:numRef></c:val>"#,
                r#"</c:ser></c:barChart></c:plotArea></c:chart>"#,
                r#"<c:externalData r:id="rId1"><c:autoUpdate val="0"/></c:externalData></c:chartSpace>"#,
            ),
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart">"#,
                r#"<w:body><w:p><w:r><w:drawing><wp:inline><wp:docPr id="10" name="Chart 1"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart r:id="rId90"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
        );
        commit_package(
            &mut pkg,
            &doc_path,
            &doc_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        let dry_out = dir.join("dry.docx");
        cmd_chart_update_data(
            &doc_path,
            Some(&dry_out),
            "0",
            Some("Updated Title".to_string()),
            Some(0),
            Some("Updated Series".to_string()),
            Some("11,22,33"),
            Some("A,B,C"),
            CommitOptions {
                dry_run: true,
                ..Default::default()
            },
            false,
        )
        .unwrap();
        assert!(!dry_out.exists());

        cmd_chart_update_data(
            &doc_path,
            None,
            "0",
            Some("Updated Title".to_string()),
            Some(0),
            Some("Updated Series".to_string()),
            Some("11,22,33"),
            Some("A,B,C"),
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let val = crate::commands::build_validate_report(&doc_path).unwrap();
        assert!(val.ok, "validate failed: {:?}", val.part_errors);

        let reopened = DocxPackage::open(&doc_path).unwrap();
        let info = apply_chart_inspect(&reopened, "0").unwrap();
        assert_eq!(info.title.as_deref(), Some("Updated Title"));
        assert_eq!(info.series[0].name.as_deref(), Some("Updated Series"));
        assert_eq!(info.series[0].categories, vec!["A", "B", "C"]);
        assert_eq!(info.series[0].values, vec![11.0, 22.0, 33.0]);
        assert_eq!(
            info.series[0].values_formula.as_deref(),
            Some("Sheet1!$B$2:$B$4")
        );

        let embedded = reopened
            .read_part_bytes("word/embeddings/Microsoft_Excel_Worksheet1.xlsx")
            .unwrap();
        let reopened_xlsx = DocxPackage::from_bytes(embedded).unwrap();
        let sheet1 = reopened_xlsx
            .read_part_string("xl/worksheets/sheet1.xml")
            .unwrap();
        assert!(sheet1.contains(r#"<c r="B1" t="inlineStr"><is><t>Updated Series</t></is></c>"#));
        assert!(sheet1.contains(r#"<c r="A4" t="inlineStr"><is><t>C</t></is></c>"#));
        assert!(sheet1.contains(r#"<c r="B4"><v>33</v></c>"#));
    }

    #[test]
    fn sync_fields_creates_settings_syncs_xrefs_and_offline_cite_preview() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_sync_fields_cli");
        let dir = _dir_guard.path().to_path_buf();
        let doc_path = dir.join("sync_src.docx");
        crate::commands::apply_new(
            &doc_path,
            "blank",
            "a4",
            Some("Sync Test"),
            Some("Author"),
            false,
        )
        .unwrap();

        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        // Ensure word/settings.xml is absent initially to test creation + registration.
        pkg.remove_part("word/settings.xml");
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
                r#"<w:body>"#,
                r#"<w:p><w:r><w:t>Figure </w:t></w:r><w:bookmarkStart w:id="1" w:name="_RefFig_1"/><w:fldSimple w:instr=" SEQ Figure \* ARABIC "><w:r><w:t>9</w:t></w:r></w:fldSimple><w:bookmarkEnd w:id="1"/><w:r><w:t>: Test caption.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>See Fig. </w:t></w:r><w:fldSimple w:instr=" REF _RefFig_1 \h "><w:r><w:t>9</w:t></w:r></w:fldSimple><w:r><w:t> </w:t></w:r>"#,
                r#"<w:fldSimple w:instr=" ADDIN ZOTERO_ITEM CSL_CITATION {&quot;citationID&quot;:&quot;C1&quot;,&quot;citationItems&quot;:[{&quot;itemData&quot;:{&quot;id&quot;:1,&quot;type&quot;:&quot;article-journal&quot;,&quot;title&quot;:&quot;Paper&quot;,&quot;author&quot;:[{&quot;family&quot;:&quot;Smith&quot;,&quot;given&quot;:&quot;Alice&quot;}],&quot;issued&quot;:{&quot;date-parts&quot;:[[2020]]}}}]} "><w:r><w:t>[1]</w:t></w:r></w:fldSimple>"#,
                r#"</w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
            ),
        );
        // Set APA Zotero preference so auto-detected style switches [1] -> (Smith, 2020)
        crate::cite_cmds::apply_cite_prefs_set(
            &mut pkg,
            &wordx_cite::ZoteroPrefsPatch {
                style_id: Some("http://www.zotero.org/styles/apa".to_string()),
                locale: Some("en-US".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        commit_package(
            &mut pkg,
            &doc_path,
            &doc_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        let opts = SyncFieldsOptions {
            offline_cite_preview: true,
            cite_style: None,
            word_refresh: false,
            zotero_refresh: false,
            zotero_port: None,
            update_fields_on_open: false,
            ..Default::default()
        };
        let rep =
            apply_sync_fields_full(&doc_path, &doc_path, &opts, CommitOptions::default()).unwrap();
        assert!(!rep.settings_created);
        assert!(!rep.settings_updated);
        assert!(!rep.update_fields_enabled);
        assert_eq!(rep.xref.seq_updated, 1);
        assert_eq!(rep.xref.ref_updated, 1);
        assert_eq!(rep.cite_style_used.as_deref(), Some("Apa7"));
        assert_eq!(rep.cite_preview.as_ref().unwrap().fields_updated, 1);

        let val = crate::commands::build_validate_report(&doc_path).unwrap();
        assert!(val.ok, "validate failed: {:?}", val.part_errors);

        let after = DocxPackage::open(&doc_path).unwrap();
        assert!(!after.has_part("word/settings.xml"));
        let after_doc = after.read_part_string("word/document.xml").unwrap();
        assert!(after_doc.contains("(Smith, 2020)"));

        // Opt-in update_fields_on_open: true creates/enables word/settings.xml <w:updateFields>
        let opt_in = apply_sync_fields_full(
            &doc_path,
            &doc_path,
            &SyncFieldsOptions {
                update_fields_on_open: true,
                ..Default::default()
            },
            CommitOptions::default(),
        )
        .unwrap();
        assert!(opt_in.settings_created);
        assert!(opt_in.settings_updated);
        assert!(opt_in.update_fields_enabled);
        let after_opt = DocxPackage::open(&doc_path).unwrap();
        assert!(
            after_opt
                .read_part_string("word/settings.xml")
                .unwrap()
                .contains(r#"<w:updateFields w:val="true"/>"#)
        );
        assert!(
            after_opt
                .read_part_string("[Content_Types].xml")
                .unwrap()
                .contains("/word/settings.xml")
        );
        assert!(
            after_opt
                .read_part_string("word/_rels/document.xml.rels")
                .unwrap()
                .contains("settings.xml")
        );
    }

    #[test]
    fn sync_fields_zotero_probe_mock_and_closed_port_graceful_fallback() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_sync_live_probe");
        let dir = _dir_guard.path().to_path_buf();
        let doc_path = dir.join("probe.docx");
        crate::commands::apply_new(
            &doc_path,
            "blank",
            "a4",
            Some("Probe"),
            Some("Author"),
            false,
        )
        .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let live_port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
            let _ = stream.flush();
        });

        let opts_live = SyncFieldsOptions {
            zotero_refresh: true,
            zotero_port: Some(live_port),
            ..Default::default()
        };
        let rep_live =
            apply_sync_fields_full(&doc_path, &doc_path, &opts_live, CommitOptions::default())
                .unwrap();
        handle.join().unwrap();
        assert_eq!(rep_live.zotero_running, Some(true));
        assert_eq!(rep_live.zotero_port, Some(live_port));
        assert!(rep_live.warnings.is_empty());

        let dead = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = dead.local_addr().unwrap().port();
        let dead_handle = std::thread::spawn(move || {
            let (mut stream, _) = dead.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(
                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            let _ = stream.flush();
        });
        let opts_closed = SyncFieldsOptions {
            zotero_refresh: true,
            zotero_port: Some(closed_port),
            ..Default::default()
        };
        let rep_closed =
            apply_sync_fields_full(&doc_path, &doc_path, &opts_closed, CommitOptions::default())
                .unwrap();
        dead_handle.join().unwrap();
        assert_eq!(rep_closed.zotero_running, Some(false));
        assert_eq!(rep_closed.zotero_port, Some(closed_port));
        assert!(!rep_closed.warnings.is_empty());

        let opts_dry_word = SyncFieldsOptions {
            word_refresh: true,
            ..Default::default()
        };
        let rep_dry = apply_sync_fields_full(
            &doc_path,
            &doc_path,
            &opts_dry_word,
            CommitOptions {
                dry_run: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(rep_dry.dry_run);
        assert_eq!(
            rep_dry.word_refresh_status.as_deref(),
            Some("skipped_dry_run")
        );
    }

    #[test]
    fn sync_fields_word_sync_and_word_refresh_ordering_and_dry_run() {
        use std::cell::RefCell;
        use wordx_bridge::{BridgeError, PageLine};

        struct MockSyncBridge {
            was_open: bool,
            events: RefCell<Vec<String>>,
            saw_update_fields_on_disk: RefCell<bool>,
        }

        impl WordBridge for MockSyncBridge {
            fn is_live(&self) -> bool {
                true
            }

            fn save_and_close(&self, _doc_path: &Path) -> Result<bool, BridgeError> {
                self.events.borrow_mut().push("save_and_close".to_string());
                Ok(self.was_open)
            }

            fn reopen(&self, _doc_path: &Path) -> Result<(), BridgeError> {
                self.events.borrow_mut().push("reopen".to_string());
                Ok(())
            }

            fn locate_phrase(
                &self,
                _doc_path: &Path,
                _phrase: &str,
            ) -> Result<Option<PageLine>, BridgeError> {
                Err(BridgeError::UnsupportedPlatform)
            }

            fn export_pdf(&self, _doc_path: &Path, _out_pdf: &Path) -> Result<(), BridgeError> {
                Err(BridgeError::UnsupportedPlatform)
            }

            fn sync_fields(&self, doc_path: &Path) -> Result<FieldSyncBridgeReport, BridgeError> {
                self.events.borrow_mut().push("sync_fields".to_string());
                let pkg = DocxPackage::open(doc_path).unwrap();
                let has_update_fields = pkg
                    .read_part_string("word/settings.xml")
                    .map(|s| s.contains("updateFields"))
                    .unwrap_or(false);
                *self.saw_update_fields_on_disk.borrow_mut() = has_update_fields;
                Ok(FieldSyncBridgeReport {
                    updated_via: "mock_word".to_string(),
                    stories_updated: 1,
                    fields_updated: 2,
                    zotero_running: None,
                    notes: vec![],
                })
            }
        }

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_sync_word_coord");
        let dir = _dir_guard.path().to_path_buf();
        let doc_path = dir.join("coord.docx");
        let canonical_equiv_dest = dir.join(".").join("coord.docx");
        crate::commands::apply_new(
            &doc_path,
            "blank",
            "a4",
            Some("Coord Test"),
            Some("Author"),
            false,
        )
        .unwrap();

        // Strip word/settings.xml initially so we can verify commit_package wrote it before sync_fields.
        {
            let mut pkg = DocxPackage::open(&doc_path).unwrap();
            pkg.remove_part("word/settings.xml");
            commit_package(
                &mut pkg,
                &doc_path,
                &doc_path,
                false,
                CommitOptions::default(),
            )
            .unwrap();
        }

        // 1. Dry-run with word_sync + word_refresh must NOT touch Word or mutate the file.
        let sha_before = sha256_file_hex(&doc_path).unwrap();
        let dry_bridge = MockSyncBridge {
            was_open: true,
            events: RefCell::new(Vec::new()),
            saw_update_fields_on_disk: RefCell::new(false),
        };
        let dry_rep = apply_sync_fields_full_with_bridge(
            &doc_path,
            &canonical_equiv_dest,
            &SyncFieldsOptions {
                word_refresh: true,
                ..Default::default()
            },
            CommitOptions {
                dry_run: true,
                word_sync: true,
                ..Default::default()
            },
            Some(&dry_bridge),
        )
        .unwrap();
        assert!(dry_rep.dry_run);
        assert_eq!(
            dry_rep.word_refresh_status.as_deref(),
            Some("skipped_dry_run")
        );
        assert!(dry_bridge.events.borrow().is_empty());
        assert_eq!(sha256_file_hex(&doc_path).unwrap(), sha_before);

        // 2. Both word_sync + word_refresh on canonical same path: save_and_close -> commit -> sync_fields -> reopen.
        // With default quiet-open (update_fields_on_open: false), updateFields is NOT injected,
        // and even if word/settings.xml had <w:updateFields>, it is stripped after live word_refresh!
        let both_bridge = MockSyncBridge {
            was_open: true,
            events: RefCell::new(Vec::new()),
            saw_update_fields_on_disk: RefCell::new(false),
        };
        let both_rep = apply_sync_fields_full_with_bridge(
            &doc_path,
            &canonical_equiv_dest,
            &SyncFieldsOptions {
                word_refresh: true,
                ..Default::default()
            },
            CommitOptions {
                word_sync: true,
                ..Default::default()
            },
            Some(&both_bridge),
        )
        .unwrap();
        assert_eq!(
            *both_bridge.events.borrow(),
            vec!["save_and_close", "sync_fields", "reopen"]
        );
        assert!(!*both_bridge.saw_update_fields_on_disk.borrow());
        assert!(!both_rep.update_fields_enabled);
        assert_eq!(both_rep.word_refresh_status.as_deref(), Some("updated"));

        // Opt-in update_fields_on_open: true writes <w:updateFields> before sync_fields sees it.
        let opt_in_bridge = MockSyncBridge {
            was_open: true,
            events: RefCell::new(Vec::new()),
            saw_update_fields_on_disk: RefCell::new(false),
        };
        let opt_in_rep = apply_sync_fields_full_with_bridge(
            &doc_path,
            &canonical_equiv_dest,
            &SyncFieldsOptions {
                word_refresh: true,
                update_fields_on_open: true,
                ..Default::default()
            },
            CommitOptions {
                word_sync: true,
                ..Default::default()
            },
            Some(&opt_in_bridge),
        )
        .unwrap();
        assert!(*opt_in_bridge.saw_update_fields_on_disk.borrow());
        assert!(opt_in_rep.update_fields_enabled);

        // Now run live word_refresh with default update_fields_on_open: false and verify pre-existing <w:updateFields> is stripped!
        let strip_bridge = MockSyncBridge {
            was_open: true,
            events: RefCell::new(Vec::new()),
            saw_update_fields_on_disk: RefCell::new(false),
        };
        let strip_rep = apply_sync_fields_full_with_bridge(
            &doc_path,
            &canonical_equiv_dest,
            &SyncFieldsOptions {
                word_refresh: true,
                update_fields_on_open: false,
                ..Default::default()
            },
            CommitOptions::default(),
            Some(&strip_bridge),
        )
        .unwrap();
        assert!(!strip_rep.update_fields_enabled);
        let post_pkg = DocxPackage::open(&doc_path).unwrap();
        assert!(
            !post_pkg
                .read_part_string("word/settings.xml")
                .unwrap()
                .contains("updateFields")
        );

        // 3. word_refresh alone (word_sync=false) still coordinates save_and_close -> sync_fields -> reopen.
        let refresh_only_bridge = MockSyncBridge {
            was_open: true,
            events: RefCell::new(Vec::new()),
            saw_update_fields_on_disk: RefCell::new(false),
        };
        apply_sync_fields_full_with_bridge(
            &doc_path,
            &doc_path,
            &SyncFieldsOptions {
                word_refresh: true,
                ..Default::default()
            },
            CommitOptions::default(),
            Some(&refresh_only_bridge),
        )
        .unwrap();
        assert_eq!(
            *refresh_only_bridge.events.borrow(),
            vec!["save_and_close", "sync_fields", "reopen"]
        );

        // 4. word_sync alone (word_refresh=false) runs save_and_close -> commit -> reopen without sync_fields.
        let sync_only_bridge = MockSyncBridge {
            was_open: true,
            events: RefCell::new(Vec::new()),
            saw_update_fields_on_disk: RefCell::new(false),
        };
        let sync_only_rep = apply_sync_fields_full_with_bridge(
            &doc_path,
            &doc_path,
            &SyncFieldsOptions::default(),
            CommitOptions {
                word_sync: true,
                ..Default::default()
            },
            Some(&sync_only_bridge),
        )
        .unwrap();
        assert_eq!(
            *sync_only_bridge.events.borrow(),
            vec!["save_and_close", "reopen"]
        );
        assert!(sync_only_rep.word_refresh_status.is_none());
    }

    #[test]
    fn sync_frontmatter_audits_and_syncs_two_sibling_docs_preserving_target_styles() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_sync_frontmatter");
        let dir = _dir_guard.path().to_path_buf();
        let src_path = dir.join("Main.docx");
        let ed_path = dir.join("Extended_Data.docx");
        let si_path = dir.join("SI.docx");

        let make_doc = |p: &Path, doc_xml: &str| {
            let empty_zip: Vec<u8> = b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00".to_vec();
            let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
            pkg.set_part_string(
                "[Content_Types].xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                    r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
                    r#"<Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/>"#,
                    r#"<Default Extension="xml" ContentType="application/xml"/>"#,
                    r#"<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>"#,
                    r#"</Types>"#,
                ),
            );
            pkg.set_part_string(
                "_rels/.rels",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                    r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>"#,
                    r#"</Relationships>"#,
                ),
            );
            pkg.set_part_string("word/document.xml", doc_xml);
            pkg.save_atomic(
                p,
                SaveOptions {
                    session_backup: false,
                    strip_quarantine: false,
                    expected_sha256: None,
                },
            )
            .unwrap();
        };

        make_doc(
            &src_path,
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>Unified Solver Attribution</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Jane Doe</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1,*</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:t>Benchmark Institute, UK</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>*Correspondence to: jane@example.org</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Abstract</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
        );
        make_doc(
            &ed_path,
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
                r#"<w:p w14:paraId="00000001"><w:pPr><w:pStyle w:val="EdTitle"/></w:pPr><w:r><w:t>Stale ED Title</w:t></w:r></w:p>"#,
                r#"<w:p w14:paraId="00000002"><w:r><w:t>Extended Data Fig. 1 | Panel A.</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        make_doc(
            &si_path,
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"><w:body>"#,
                r#"<w:p w14:paraId="00000003"><w:pPr><w:pStyle w:val="SiTitle"/></w:pPr><w:r><w:t>Stale SI Title</w:t></w:r></w:p>"#,
                r#"<w:p w14:paraId="00000004"><w:r><w:t>Supplementary Fig. 1 | Panel S1.</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );

        let chk = apply_sync_frontmatter(
            &src_path,
            &[ed_path.clone(), si_path.clone()],
            Some(8),
            true,
            CommitOptions::default(),
        )
        .unwrap();
        assert!(!chk.all_in_sync);
        assert_eq!(chk.targets.len(), 2);

        let synced = apply_sync_frontmatter(
            &src_path,
            &[ed_path.clone(), si_path.clone()],
            Some(8),
            false,
            CommitOptions::default(),
        )
        .unwrap();
        assert!(!synced.all_in_sync);
        assert_eq!(synced.targets[0].report.updated_count, 1);
        assert_eq!(synced.targets[0].report.inserted_count, 3);

        let ed_pkg = DocxPackage::open(&ed_path).unwrap();
        let ed_xml = ed_pkg.read_part_string("word/document.xml").unwrap();
        assert!(ed_xml.contains(r#"<w:pStyle w:val="EdTitle"/>"#));
        assert!(ed_xml.contains("Unified Solver Attribution"));
        assert!(ed_xml.contains(r#"<w:vertAlign w:val="superscript"/>"#));
        assert!(ed_xml.contains("Extended Data Fig. 1 | Panel A."));
        assert!(ed_xml.contains(r#"mc:Ignorable="w14""#));

        let recheck = apply_sync_frontmatter(
            &src_path,
            &[ed_path, si_path],
            Some(8),
            true,
            CommitOptions::default(),
        )
        .unwrap();
        assert!(recheck.all_in_sync);
    }

    #[test]
    fn sync_frontmatter_stages_all_targets_before_writing_and_supports_output_dir_and_check_only_error()
     {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_sync_fm_staged");
        let dir = _dir_guard.path();
        let src_path = dir.join("master.docx");
        let ch1_path = dir.join("ch1.docx");
        let corrupt_path = dir.join("ch2_corrupt.docx");

        let make_doc = |path: &Path, doc_xml: &str| {
            let empty_zip: Vec<u8> =
                b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                    .to_vec();
            let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
            pkg.set_part_string(
                "[Content_Types].xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
            );
            pkg.set_part_string("word/document.xml", doc_xml);
            pkg.save_atomic(path, SaveOptions::default()).unwrap();
        };

        make_doc(
            &src_path,
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>Master Manuscript Title</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Alice Smith</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Introduction</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        make_doc(
            &ch1_path,
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>Outdated Chapter Title</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Chapter 1 body.</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        fs::write(&corrupt_path, b"not-a-valid-zip").unwrap();

        let ch1_before = fs::read(&ch1_path).unwrap();

        // 1. Valid target followed by corrupt target must fail and leave ch1 byte-identical
        let err = apply_sync_frontmatter(
            &src_path,
            &[ch1_path.clone(), corrupt_path],
            Some(8),
            false,
            CommitOptions::default(),
        )
        .unwrap_err();
        assert!(err.contains("ch2_corrupt.docx"), "err: {err}");
        assert_eq!(
            fs::read(&ch1_path).unwrap(),
            ch1_before,
            "first target must remain untouched when a later target fails"
        );

        // 2. cmd_sync_frontmatter --check-only returns exit-code-2 validation error on divergence
        let check_err = cmd_sync_frontmatter(
            &src_path,
            std::slice::from_ref(&ch1_path),
            Some(8),
            true,
            None,
            CommitOptions::default(),
            true,
        )
        .unwrap_err();
        assert_eq!(
            check_err,
            SyncFrontmatterError::ParityCheckFailed {
                diverged: 1,
                total: 1,
            }
        );
        assert_eq!(
            check_err.exit_code(),
            crate::commands::EXIT_VALIDATION_OR_LINT_FAIL,
            "check_err: {check_err}"
        );

        // 3. --output-dir writes synced copy into output dir and leaves original ch1 untouched
        let out_dir = dir.join("synced_out");
        let rep = apply_sync_frontmatter_with_output_dir(
            &src_path,
            std::slice::from_ref(&ch1_path),
            Some(8),
            false,
            Some(&out_dir),
            CommitOptions::default(),
        )
        .unwrap();
        assert_eq!(rep.targets.len(), 1);
        assert_eq!(fs::read(&ch1_path).unwrap(), ch1_before);
        let synced_ch1 = out_dir.join("ch1.docx");
        assert!(synced_ch1.is_file());
        let synced_xml = DocxPackage::open(&synced_ch1)
            .unwrap()
            .read_part_string("word/document.xml")
            .unwrap();
        assert!(synced_xml.contains("Master Manuscript Title"));

        // 4. --check-only succeeds (Ok(())) on the synced copy
        cmd_sync_frontmatter(
            &src_path,
            std::slice::from_ref(&synced_ch1),
            Some(8),
            true,
            None,
            CommitOptions::default(),
            true,
        )
        .unwrap();
    }

    #[test]
    fn safe_streamed_media_filename_rejects_traversal_and_unsafe_names() {
        assert_eq!(
            safe_streamed_media_filename("assets/chart1.png").unwrap(),
            "chart1.png"
        );
        assert_eq!(
            safe_streamed_media_filename("chart1.png").unwrap(),
            "chart1.png"
        );
        for bad in [
            "",
            ".",
            "..",
            "assets/",
            "assets/.",
            "assets/..",
            "assets\\evil.png",
            "C:evil.png",
            "evil.png:stream",
            "assets/CON.png",
            "assets/NUL",
            "assets/com1.jpg",
            "assets/bad\0.png",
        ] {
            assert!(
                safe_streamed_media_filename(bad).is_err(),
                "expected '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn apply_export_md_streams_media_matching_export_markdown() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_export_md_stream");
        let dir = _dir_guard.path().to_path_buf();

        let docx_path = dir.join("figures.docx");
        let md_path = dir.join("out.md");
        let media_dir = dir.join("media");

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
                r#"<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>"#,
                r#"<Default Extension="xml" ContentType="application/xml"/>"#,
                r#"<Default Extension="png" ContentType="image/png"/>"#,
                r#"<Default Extension="jpg" ContentType="image/jpeg"/>"#,
                r#"<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>"#,
                r#"</Types>"#,
            ),
        );
        pkg.set_part_string(
            "_rels/.rels",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>"#,
                r#"</Relationships>"#,
            ),
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>Intro</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Fig 1" descr="Alpha plot"/><a:graphic><a:graphicData><a:blip r:embed="rId1"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
                r#"<w:p><w:r><w:drawing><wp:inline><wp:docPr id="2" name="Fig 2" descr="Beta photo"/><a:graphic><a:graphicData><a:blip r:embed="rId2"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
                r#"<w:p><w:r><w:drawing><wp:inline><wp:docPr id="3" name="Fig 1b" descr="Alpha repeat"/><a:graphic><a:graphicData><a:blip r:embed="rId1"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/fig1.png"/>"#,
                r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/fig2.jpg"/>"#,
                r#"</Relationships>"#,
            ),
        );
        pkg.set_part_bytes("word/media/fig1.png", vec![0x89, b'P', b'N', b'G', 10, 20]);
        pkg.set_part_bytes("word/media/fig2.jpg", vec![0xFF, 0xD8, 0xFF, 30, 40, 50]);
        pkg.set_part_bytes("word/media/unused.png", vec![7, 7, 7]);
        pkg.save_atomic(
            &docx_path,
            SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let (rep, md_text) =
            apply_export_md(&docx_path, Some(&md_path), Some(&media_dir), "final", false).unwrap();

        let reopened = DocxPackage::open(&docx_path).unwrap();
        let mut expected_media: std::collections::BTreeMap<String, Vec<u8>> =
            std::collections::BTreeMap::new();
        let expected = wordx_review::export_markdown_with_ext_opts(
            &PkgStore(&reopened),
            &wordx_review::ExportMarkdownExtOptions {
                base: ExportMarkdownOptions {
                    view: MarkdownView::Final,
                    frontmatter: false,
                    extract_media_prefix: Some("media".to_string()),
                },
                include_comments: false,
                para_range: None,
            },
            &mut |rel_path, bytes| {
                expected_media.insert(rel_path.to_string(), bytes.to_vec());
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(rep.media_files_written, expected_media.len());
        assert_eq!(rep.media_files_written, 2);
        assert_eq!(md_text, expected.markdown);
        assert_eq!(fs::read_to_string(&md_path).unwrap(), expected.markdown);
        for (rel_path, bytes) in &expected_media {
            let fname = rel_path.rsplit('/').next().unwrap();
            assert_eq!(fs::read(media_dir.join(fname)).unwrap(), *bytes);
        }
        assert!(!media_dir.join("unused.png").exists());
    }

    #[test]
    fn cmd_link_update_commits_atomically_across_body_and_footnotes_with_if_match() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_cmd_link_update");
        let dir = _dir_guard.path().to_path_buf();

        let docx_path = dir.join("manuscript.docx");
        let empty_zip =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
                r#"<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>"#,
                r#"<Default Extension="xml" ContentType="application/xml"/>"#,
                r#"<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>"#,
                r#"<Override PartName="/word/footnotes.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footnotes+xml"/>"#,
                r#"</Types>"#,
            ),
        );
        pkg.set_part_string(
            "_rels/.rels",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>"#,
                r#"</Relationships>"#,
            ),
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
                r#"<w:p><w:hyperlink r:id="rId10"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr><w:t>https://example.org/old-repo</w:t></w:r></w:hyperlink><w:r><w:footnoteReference w:id="1"/></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
        );
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rId10" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/old-repo" TargetMode="External"/>"#,
                r#"<Relationship Id="rId11" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes" Target="footnotes.xml"/>"#,
                r#"</Relationships>"#,
            ),
        );
        pkg.set_part_string(
            "word/footnotes.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
                r#"<w:footnote w:id="1"><w:p><w:hyperlink r:id="rId1"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr><w:t>https://example.org/old-note</w:t></w:r></w:hyperlink></w:p></w:footnote>"#,
                r#"</w:footnotes>"#,
            ),
        );
        pkg.set_part_string(
            "word/_rels/footnotes.xml.rels",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/old-note" TargetMode="External"/>"#,
                r#"</Relationships>"#,
            ),
        );
        pkg.save_atomic(
            &docx_path,
            SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let sha = sha256_file_hex(&docx_path).unwrap();
        // Wrong if_match must fail before overwriting.
        let err = cmd_link_update(
            &docx_path,
            None,
            Some("https://example.org/old-repo"),
            None,
            "https://example.org/new-repo",
            false,
            None,
            None,
            CommitOptions {
                dry_run: false,
                word_sync: false,
                session_backup: false,
                expected_sha256: Some("0000deadbeef".to_string()),
                diff: false,
            },
            true,
        )
        .unwrap_err();
        assert!(err.contains("CONFLICT_SHA256") || err.contains("concurrent"));

        // Matching if_match updates body hyperlink cleanly.
        cmd_link_update(
            &docx_path,
            None,
            Some("https://example.org/old-repo"),
            None,
            "https://example.org/new-repo",
            false,
            None,
            Some("body"),
            CommitOptions {
                dry_run: false,
                word_sync: false,
                session_backup: false,
                expected_sha256: Some(sha),
                diff: false,
            },
            true,
        )
        .unwrap();

        // Update footnotes part hyperlink too.
        cmd_link_update(
            &docx_path,
            None,
            Some("https://example.org/old-note"),
            None,
            "https://example.org/new-note",
            false,
            None,
            Some("footnotes"),
            CommitOptions {
                dry_run: false,
                word_sync: false,
                session_backup: false,
                expected_sha256: None,
                diff: false,
            },
            true,
        )
        .unwrap();

        let body_rep = build_link_check_report_for_part(&docx_path, Some("document")).unwrap();
        assert!(body_rep.ok);
        assert_eq!(body_rep.total, 1);
        let fn_rep = build_link_check_report_for_part(&docx_path, Some("footnotes")).unwrap();
        assert!(fn_rep.ok);
        assert_eq!(fn_rep.total, 1);

        let reopened = DocxPackage::open(&docx_path).unwrap();
        let body_items = list_hyperlinks(
            &reopened.read_part_string("word/document.xml").unwrap(),
            &reopened
                .read_part_string("word/_rels/document.xml.rels")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            body_items[0].url.as_deref(),
            Some("https://example.org/new-repo")
        );
        assert_eq!(body_items[0].text, "https://example.org/new-repo");

        let fn_items = list_hyperlinks(
            &reopened.read_part_string("word/footnotes.xml").unwrap(),
            &reopened
                .read_part_string("word/_rels/footnotes.xml.rels")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            fn_items[0].url.as_deref(),
            Some("https://example.org/new-note")
        );
        assert_eq!(fn_items[0].text, "https://example.org/new-note");
    }

    #[test]
    fn sanitize_clear_update_fields_and_dirty_attrs_across_parts() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_san_clear_uf");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("dirty.docx");

        crate::commands::apply_new(&path, "blank", "a4", Some("Dirty"), Some("Author"), false)
            .unwrap();
        {
            let mut pkg = DocxPackage::open(&path).unwrap();
            pkg.set_part_string(
                "word/settings.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                    r#"<w:updateFields w:val="true"/>"#,
                    r#"</w:settings>"#,
                ),
            );
            pkg.set_part_string(
                "word/document.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                    r#"<w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r><w:r><w:instrText> PAGE </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                    r#"<w:sectPr/></w:body></w:document>"#,
                ),
            );
            pkg.set_part_string(
                "word/header1.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                    r#"<w:p><w:fldSimple w:instr=" PAGE " w:dirty="1"><w:r><w:t>1</w:t></w:r></w:fldSimple></w:p>"#,
                    r#"</w:hdr>"#,
                ),
            );
            pkg.set_part_string(
                "word/footnotes.xml",
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                    r#"<w:footnote w:id="1"><w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r><w:r><w:instrText> SEQ Note </w:instrText></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p></w:footnote>"#,
                    r#"</w:footnotes>"#,
                ),
            );
            commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();
        }

        let before_issues = crate::commands::build_lint_issues(
            &DocxPackage::open(&path).unwrap(),
            LintProfile::Academic,
        )
        .unwrap();
        assert!(
            before_issues
                .iter()
                .any(|i| i.code == "FIELD_UPDATE_ON_OPEN"),
            "expected FIELD_UPDATE_ON_OPEN lint before sanitize: {before_issues:?}"
        );

        let mut pkg = DocxPackage::open(&path).unwrap();
        let rep = apply_sanitize_with_security(
            &mut pkg,
            None,
            false,
            false,
            false,
            SanitizeSecurityOptions {
                clear_update_fields: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(rep.update_fields_cleared);
        assert_eq!(rep.dirty_fields_cleared, 3);
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        let after_pkg = DocxPackage::open(&path).unwrap();
        let after_issues =
            crate::commands::build_lint_issues(&after_pkg, LintProfile::Academic).unwrap();
        assert!(
            !after_issues
                .iter()
                .any(|i| i.code == "FIELD_UPDATE_ON_OPEN"),
            "expected no FIELD_UPDATE_ON_OPEN after sanitize: {after_issues:?}"
        );

        // Second pass is zero-touch
        let mut pkg2 = DocxPackage::open(&path).unwrap();
        let rep2 = apply_sanitize_with_security(
            &mut pkg2,
            None,
            false,
            false,
            false,
            SanitizeSecurityOptions {
                clear_update_fields: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!rep2.update_fields_cleared);
        assert_eq!(rep2.dirty_fields_cleared, 0);
        assert!(pkg2.modified_part_names().is_empty());
    }

    #[test]
    fn export_md_with_opts_supports_section_scoping_comments_and_media_streaming() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_export_md_ext_test");
        let dir = _dir_guard.path();
        let docx_path = dir.join("sec_comments.docx");
        let out_md = dir.join("methods.md");
        let media_dir = dir.join("media");
        crate::commands::apply_new(&docx_path, "blank", "a4", None, None, true).unwrap();

        let png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x10\x00\x00\x00\x10\x08\x02\x00\x00\x00\x90\x91\x68\x36".to_vec();
        let mut pkg = DocxPackage::open(&docx_path).unwrap();
        pkg.set_part_bytes("word/media/chart1.png", png_bytes);
        let ct = pkg.read_part_string("[Content_Types].xml").unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            &ct.replace(
                "</Types>",
                r#"<Default Extension="png" ContentType="image/png"/><Override PartName="/word/comments.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml"/></Types>"#,
            ),
        );
        let rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        pkg.set_part_string(
            "word/_rels/document.xml.rels",
            &rels.replace(
                "</Relationships>",
                r#"<Relationship Id="rId20" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/chart1.png"/><Relationship Id="rId21" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="comments.xml"/></Relationships>"#,
            ),
        );
        pkg.set_part_string(
            "word/comments.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:comment w:id="1" w:author="ReviewerA" w:date="2026-10-01T00:00:00Z" w:initials="RA"><w:p><w:r><w:t>Check Methods sample size.</w:t></w:r></w:p></w:comment>"#,
                r#"</w:comments>"#,
            ),
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">"#,
                r#"<w:body>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Introduction</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Intro background text.</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Methods</w:t></w:r></w:p>"#,
                r#"<w:p><w:commentRangeStart w:id="1"/><w:r><w:t>Methods protocol body.</w:t></w:r><w:commentRangeEnd w:id="1"/><w:r><w:commentReference w:id="1"/></w:r></w:p>"#,
                r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="914400" cy="914400"/><wp:docPr id="1" name="Chart"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:blipFill><a:blip r:embed="rId20"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Results</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Final results excluded from Methods export.</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(
            &mut pkg,
            &docx_path,
            &docx_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        let (rep, md_text) = apply_export_md_with_opts(
            &docx_path,
            Some(&out_md),
            Some(&media_dir),
            "final",
            false,
            true,
            Some("Methods"),
        )
        .unwrap();
        assert_eq!(rep.section.as_deref(), Some("Methods"));
        assert!(rep.include_comments);
        assert_eq!(rep.media_files_written, 1);
        assert!(media_dir.join("chart1.png").exists());
        assert!(md_text.contains("# Methods"));
        assert!(md_text.contains("Methods protocol body."));
        assert!(md_text.contains("Check Methods sample size."));
        assert!(!md_text.contains("Intro background text."));
        assert!(!md_text.contains("Final results excluded"));
    }

    fn build_metadata_test_pkg() -> DocxPackage {
        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/><Override PartName="/docProps/app.xml" ContentType="application/vnd.openxmlformats-officedocument.extended-properties+xml"/></Types>"#,
        );
        pkg.set_part_string(
            "docProps/core.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/">"#,
                r#"<dc:title>Manuscript Title</dc:title>"#,
                r#"<dc:creator>Alice Researcher</dc:creator>"#,
                r#"<cp:lastPrinted>2026-01-01T00:00:00Z</cp:lastPrinted>"#,
                r#"</cp:coreProperties>"#,
            ),
        );
        pkg.set_part_string(
            "docProps/app.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">"#,
                r#"<Template>Nature.dotx</Template>"#,
                r#"<Company>Research Institute</Company>"#,
                r#"</Properties>"#,
            ),
        );
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing">"#,
                r#"<w:body>"#,
                r#"<w:p w:rsidR="00AA1122"><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Fig1"/></wp:inline></w:drawing></w:r></w:p>"#,
                r#"<w:p><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Fig2"/></wp:inline></w:drawing></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.set_part_bytes("word/media/unused.png", vec![1u8; 32]);
        pkg
    }

    #[test]
    fn sanitize_preserves_metadata_for_targeted_flags_and_respects_overrides() {
        // 1. Targeted --prune-unused-media preserves core.xml and app.xml metadata.
        let mut pkg_media = build_metadata_test_pkg();
        let rep_media = apply_sanitize_with_opts(&mut pkg_media, None, false, true, false).unwrap();
        assert!(rep_media.core_fields_cleared.is_empty());
        assert!(rep_media.app_fields_cleared.is_empty());
        assert_eq!(
            rep_media.pruned_media_parts,
            vec!["word/media/unused.png".to_string()]
        );
        let meta_media = inspect_package_metadata(&pkg_media).unwrap();
        assert_eq!(meta_media.creator.as_deref(), Some("Alice Researcher"));
        assert_eq!(meta_media.title.as_deref(), Some("Manuscript Title"));
        assert_eq!(meta_media.template.as_deref(), Some("Nature.dotx"));
        assert_eq!(meta_media.company.as_deref(), Some("Research Institute"));

        // 2. Targeted --fix-docpr-ids preserves core.xml and app.xml metadata.
        let mut pkg_docpr = build_metadata_test_pkg();
        let rep_docpr = apply_sanitize_with_opts(&mut pkg_docpr, None, false, false, true).unwrap();
        assert!(rep_docpr.core_fields_cleared.is_empty());
        assert!(rep_docpr.app_fields_cleared.is_empty());
        assert_eq!(rep_docpr.docpr_ids_reassigned, 1);
        let meta_docpr = inspect_package_metadata(&pkg_docpr).unwrap();
        assert_eq!(meta_docpr.creator.as_deref(), Some("Alice Researcher"));
        assert_eq!(meta_docpr.title.as_deref(), Some("Manuscript Title"));
        assert_eq!(meta_docpr.template.as_deref(), Some("Nature.dotx"));
        assert_eq!(meta_docpr.company.as_deref(), Some("Research Institute"));

        // 2b. Targeted --clear-update-fields alone also preserves core.xml and app.xml metadata.
        let mut pkg_uf = build_metadata_test_pkg();
        let rep_uf = apply_sanitize_with_security(
            &mut pkg_uf,
            None,
            false,
            false,
            false,
            SanitizeSecurityOptions {
                clear_update_fields: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(rep_uf.core_fields_cleared.is_empty());
        assert!(rep_uf.app_fields_cleared.is_empty());
        let meta_uf = inspect_package_metadata(&pkg_uf).unwrap();
        assert_eq!(meta_uf.creator.as_deref(), Some("Alice Researcher"));
        assert_eq!(meta_uf.company.as_deref(), Some("Research Institute"));

        // 2c. Privacy/submission scrubbing flags (e.g. strip_rsids / strip_hidden_text) still scrub metadata by default.
        let mut pkg_privacy = build_metadata_test_pkg();
        let rep_privacy = apply_sanitize_with_security(
            &mut pkg_privacy,
            None,
            true,
            false,
            false,
            SanitizeSecurityOptions {
                strip_hidden_text: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            rep_privacy
                .core_fields_cleared
                .contains(&"creator".to_string())
        );
        assert!(
            rep_privacy
                .app_fields_cleared
                .contains(&"Company".to_string())
        );
        assert!(rep_privacy.rsids_removed > 0);
        let meta_privacy = inspect_package_metadata(&pkg_privacy).unwrap();
        assert!(!meta_privacy.has_identifying_metadata);

        // 3. Bare sanitize (no targeted flags) still scrubs metadata and deletes lastPrinted.
        let mut pkg_bare = build_metadata_test_pkg();
        let rep_bare = apply_sanitize(&mut pkg_bare, None, false).unwrap();
        assert!(
            rep_bare
                .core_fields_cleared
                .contains(&"creator".to_string())
        );
        assert!(rep_bare.core_fields_cleared.contains(&"title".to_string()));
        assert!(
            rep_bare
                .core_fields_cleared
                .contains(&"lastPrinted".to_string())
        );
        assert!(
            rep_bare
                .app_fields_cleared
                .contains(&"Template".to_string())
        );
        assert!(rep_bare.app_fields_cleared.contains(&"Company".to_string()));
        let meta_bare = inspect_package_metadata(&pkg_bare).unwrap();
        assert!(!meta_bare.has_identifying_metadata);
        let core_bare = pkg_bare.read_part_string("docProps/core.xml").unwrap();
        assert!(!core_bare.contains("lastPrinted"));

        // 4. Explicit strip_metadata = Some(true) scrubs metadata alongside targeted flags.
        let mut pkg_force_strip = build_metadata_test_pkg();
        let rep_force_strip = apply_sanitize_with_options(
            &mut pkg_force_strip,
            SanitizeOptions {
                prune_unused_media: true,
                strip_metadata: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!rep_force_strip.core_fields_cleared.is_empty());
        assert!(!rep_force_strip.app_fields_cleared.is_empty());
        assert_eq!(rep_force_strip.pruned_media_parts.len(), 1);
        let meta_force_strip = inspect_package_metadata(&pkg_force_strip).unwrap();
        assert!(!meta_force_strip.has_identifying_metadata);

        // 5. Explicit strip_metadata = Some(false) preserves metadata even on bare or privacy-scrub sanitize.
        let mut pkg_force_keep = build_metadata_test_pkg();
        let rep_force_keep = apply_sanitize_with_options(
            &mut pkg_force_keep,
            SanitizeOptions {
                strip_rsids: true,
                strip_metadata: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(rep_force_keep.core_fields_cleared.is_empty());
        assert!(rep_force_keep.app_fields_cleared.is_empty());
        assert!(rep_force_keep.rsids_removed > 0);
        let meta_force_keep = inspect_package_metadata(&pkg_force_keep).unwrap();
        assert_eq!(meta_force_keep.creator.as_deref(), Some("Alice Researcher"));
        assert_eq!(
            meta_force_keep.company.as_deref(),
            Some("Research Institute")
        );
    }

    #[test]
    fn math_insert_numbered_strips_outer_delimiters() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_math_num_delim");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("eq_strip.docx");
        crate::commands::apply_new(&path, "nature", "a4", Some("Eq"), Some("Author"), false)
            .unwrap();

        let mut pkg = DocxPackage::open(&path).unwrap();
        let r = apply_math_insert_numbered(
            &mut pkg,
            Some("p0"),
            None,
            r"$$E = m c^2$$",
            Some("1"),
            Some("tabs"),
            false,
        )
        .unwrap();
        assert_eq!(r.label, "(1)");
        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        assert!(doc_xml.contains("<m:oMath"));
        assert!(!doc_xml.contains("<m:t>$$"));
    }

    #[test]
    fn math_list_replace_and_delete_roundtrip() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_math_crud");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("math_crud.docx");
        crate::commands::apply_new(&path, "blank", "a4", None, None, true).unwrap();

        {
            let mut pkg = DocxPackage::open(&path).unwrap();
            let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
            let o1 = wordx_omml::compile_latex_to_omml("x^2", false).unwrap();
            let o2 = wordx_omml::compile_latex_to_omml(r"\alpha + \beta", false).unwrap();
            let body = format!(
                r#"<w:body><w:p><w:r><w:t>First </w:t></w:r>{o1}<w:r><w:t> and </w:t></w:r>{o2}</w:p><w:sectPr/></w:body>"#
            );
            let start = doc_xml.find("<w:body>").unwrap();
            let end = doc_xml.find("</w:body>").unwrap() + "</w:body>".len();
            let mut updated = String::new();
            updated.push_str(&doc_xml[..start]);
            updated.push_str(&body);
            updated.push_str(&doc_xml[end..]);
            let updated =
                wordx_span::ensure_part_xmlns(&updated, "xmlns:m", wordx_span::OMML_NS_URI)
                    .unwrap();
            pkg.set_part_string("word/document.xml", &updated);
            commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();
        }

        let pkg = DocxPackage::open(&path).unwrap();
        let entries = list_math_entries_with_scope(&pkg, None, &ScopeQuery::default()).unwrap();
        assert_eq!(entries.len(), 2);

        cmd_math_replace(
            &path,
            None,
            None,
            None,
            Some("p0"),
            Some(1),
            None,
            "y^3",
            false,
            false,
            true,
            "Reviewer",
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let pkg_after_rep = DocxPackage::open(&path).unwrap();
        let entries_after_rep =
            list_math_entries_with_scope(&pkg_after_rep, None, &ScopeQuery::default()).unwrap();
        assert_eq!(entries_after_rep.len(), 2);
        assert!(entries_after_rep[1].readable.contains('y'));
        let doc_after_rep = pkg_after_rep.read_part_string("word/document.xml").unwrap();
        assert!(doc_after_rep.contains("<w:delText"));

        cmd_math_delete(
            &path,
            None,
            None,
            Some(0),
            None,
            None,
            None,
            true,
            "Reviewer",
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let pkg_after_del = DocxPackage::open(&path).unwrap();
        let entries_after_del =
            list_math_entries_with_scope(&pkg_after_del, None, &ScopeQuery::default()).unwrap();
        assert_eq!(entries_after_del.len(), 1);
        let val = crate::commands::build_validate_report(&path).unwrap();
        assert!(val.ok, "validate failed: {:?}", val.part_errors);
    }

    #[test]
    fn cli_math_replace_track_flows_end_to_end() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_math_replace_track_e2e");
        let dir = _dir_guard.path().to_path_buf();
        let path = dir.join("math_replace_track.docx");
        crate::commands::apply_new(&path, "nature", "a4", Some("Eq"), Some("Author"), false)
            .unwrap();

        {
            let mut pkg = DocxPackage::open(&path).unwrap();
            let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
            let o1 = wordx_omml::compile_latex_to_omml("x^2", false).unwrap();
            let body = format!(
                r#"<w:body><w:p><w:r><w:t xml:space="preserve">Value </w:t></w:r>{o1}<w:r><w:t xml:space="preserve"> holds.</w:t></w:r></w:p><w:sectPr/></w:body>"#
            );
            let start = doc_xml.find("<w:body>").unwrap();
            let end = doc_xml.find("</w:body>").unwrap() + "</w:body>".len();
            let mut updated = String::new();
            updated.push_str(&doc_xml[..start]);
            updated.push_str(&body);
            updated.push_str(&doc_xml[end..]);
            let updated =
                wordx_span::ensure_part_xmlns(&updated, "xmlns:m", wordx_span::OMML_NS_URI)
                    .unwrap();
            pkg.set_part_string("word/document.xml", &updated);
            commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();
        }

        // Flow 1: math replace --track -> edit replace-text --track with {{MATH}}.
        cmd_math_replace(
            &path,
            None,
            None,
            None,
            Some("p0"),
            Some(0),
            None,
            "y^3",
            false,
            false,
            true,
            "Reviewer",
            CommitOptions::default(),
            false,
        )
        .unwrap();

        crate::edit_cmds::cmd_edit_replace(
            &path,
            None,
            None,
            Some("p0"),
            None,
            "Value {{MATH}} holds.",
            "Updated {{MATH}} remains valid.",
            false,
            false,
            true,
            true,
            false,
            "Reviewer",
            CommitOptions::default(),
            false,
        )
        .unwrap();

        // Flow 2: math insert-numbered --layout table -> math replace --track -> review accept-all --dry-run (0 [H001]).
        {
            let mut pkg = DocxPackage::open(&path).unwrap();
            let eq_rep = apply_math_insert_numbered(
                &mut pkg,
                Some("p0"),
                None,
                "E = m c^2",
                Some("1"),
                Some("table"),
                false,
            )
            .unwrap();
            assert_eq!(eq_rep.layout, "table");
            commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();
        }

        let tbl_math_para = {
            let pkg = DocxPackage::open(&path).unwrap();
            let entries = list_math_entries_with_scope(&pkg, None, &ScopeQuery::default()).unwrap();
            format!("p{}", entries.last().unwrap().para_idx.unwrap())
        };
        cmd_math_replace(
            &path,
            None,
            None,
            None,
            Some(&tbl_math_para),
            Some(0),
            None,
            r"E = \gamma m c^2",
            false,
            false,
            true,
            "Reviewer",
            CommitOptions::default(),
            false,
        )
        .unwrap();

        // Dry-run accept-all must report 0 H001 hazards.
        let pkg_before_accept = DocxPackage::open(&path).unwrap();
        let doc_before_accept = pkg_before_accept
            .read_part_string("word/document.xml")
            .unwrap();
        let idx_before = DocumentIndex::parse(&doc_before_accept).unwrap();
        let (acc_dry, dry_rep) =
            wordx_review::accept_all_revisions(&doc_before_accept, &idx_before).unwrap();
        assert!(
            dry_rep.hazards.is_empty(),
            "unexpected accept-all hazards: {:?}",
            dry_rep.hazards
        );
        let acc_idx = DocumentIndex::parse(&acc_dry).unwrap();
        assert_eq!(acc_idx.paragraphs[0].final_text, "Updated  remains valid.");
        assert_eq!(acc_idx.math_spans.len(), 2);

        // Actual CLI accept-all + package validation.
        crate::edit_cmds::cmd_review_accept_all(
            &path,
            None,
            false,
            CommitOptions::default(),
            false,
        )
        .unwrap();
        let val = crate::commands::build_validate_report(&path).unwrap();
        assert!(val.ok, "validate failed: {:?}", val.part_errors);
    }

    #[test]
    fn cli_math_insert_numbered_respects_gutter_for_tabs_and_centered_table() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_math_gutter");
        let dir = _dir_guard.path();
        let path = dir.join("eq_gutter.docx");

        crate::commands::apply_new(&path, "blank", "a4", None, None, true).unwrap();
        let mut pkg = DocxPackage::open(&path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>First section</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1304" w:bottom="1440" w:left="1304" w:gutter="284"/></w:sectPr></w:pPr></w:p>"#,
                r#"<w:p><w:r><w:t>Second section</w:t></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:gutter="400"/></w:sectPr>"#,
                r#"</w:body></w:document>"#,
            ),
        );
        commit_package(&mut pkg, &path, &path, false, CommitOptions::default()).unwrap();

        // Sec 0: 11906 - 1304 - 1304 - 284 = 9014 (table + tabs)
        {
            let mut pkg_edit = DocxPackage::open(&path).unwrap();
            let rep_tbl = apply_math_insert_numbered(
                &mut pkg_edit,
                Some("p0"),
                None,
                "E = mc^2",
                Some("1"),
                Some("table"),
                false,
            )
            .unwrap();
            assert_eq!(rep_tbl.printable_width_dxa, 9014);
            let rep_tabs = apply_math_insert_numbered(
                &mut pkg_edit,
                Some("p0"),
                None,
                "a + b = c",
                Some("2"),
                Some("tabs"),
                false,
            )
            .unwrap();
            assert_eq!(rep_tabs.printable_width_dxa, 9014);
            commit_package(&mut pkg_edit, &path, &path, false, CommitOptions::default()).unwrap();
        }

        // Sec 1 (landscape + 400 gutter): 16838 - 1440 - 1440 - 400 = 13558
        cmd_math_insert_numbered(
            &path,
            None,
            Some("Second section"),
            None,
            r"\frac{x}{y}",
            Some("3"),
            Some("table"),
            true,
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let pkg_out = DocxPackage::open(&path).unwrap();
        let doc_out = pkg_out.read_part_string("word/document.xml").unwrap();
        assert!(doc_out.contains(r#"<w:tab w:val="center" w:pos="4507"/>"#));
        assert!(doc_out.contains(r#"<w:tab w:val="right" w:pos="9014"/>"#));
        assert!(doc_out.contains(
            r#"<w:tblPr><w:tblW w:w="9014" w:type="dxa"/><w:jc w:val="center"/><w:tblBorders>"#
        ));
        assert!(
            doc_out.contains(
                r#"<w:gridCol w:w="1352"/><w:gridCol w:w="6310"/><w:gridCol w:w="1352"/>"#
            )
        );
        assert!(doc_out.contains(
            r#"<w:tblPr><w:tblW w:w="13558" w:type="dxa"/><w:jc w:val="center"/><w:tblBorders>"#
        ));

        let val = crate::commands::build_validate_report(&path).unwrap();
        assert!(val.ok, "validate failed: {:?}", val.part_errors);
    }
}
