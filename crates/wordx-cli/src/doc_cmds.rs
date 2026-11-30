use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use wordx_bridge::{render_pdf_pages, select_bridge};
use wordx_pkg::DocxPackage;
use wordx_review::{
    AddBookmarkResult, AddHyperlinkResult, AddListOptions, AddNoteResult, BrokenHyperlink,
    DeleteBookmarkResult, ListItemInput, ListKind, MediaAuditReport, MetadataReport, NoteKind,
    ParaSelector, RestartListResult, SanitizeReport, SdtSelector, SdtSetReport, add_bookmark,
    add_hyperlink, add_list_items_with_opts, add_note, anonymize_authors_in_xml,
    audit_media_references, delete_bookmark, delete_note_with_opts, ensure_notes_in_content_types,
    ensure_notes_in_rels, fix_duplicate_docpr_ids_in_parts, inspect_metadata, list_bookmarks,
    list_hyperlinks, list_notes, list_numbered_paragraphs, prune_content_type_overrides_for_parts,
    prune_unused_media_rels_in_xml, restart_list_range, sanitize_app_xml, sanitize_core_xml,
    sdt_get, sdt_list, sdt_set, strip_rsids_in_xml,
};
use wordx_span::DocumentIndex;

use crate::commands::{CommitOptions, commit_package, parse_range};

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
            println!("[#{} | {}] {}", n.id, loc, n.text);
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

    if pkg.has_part("[Content_Types].xml") {
        let ct = pkg
            .read_part_string("[Content_Types].xml")
            .map_err(|e| e.to_string())?;
        let (ct2, changed) =
            ensure_notes_in_content_types(&ct, kind).map_err(|e| e.to_string())?;
        if changed {
            pkg.set_part_string("[Content_Types].xml", &ct2);
        }
    }
    if pkg.has_part("word/_rels/document.xml.rels") {
        let rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .map_err(|e| e.to_string())?;
        let (rels2, changed) = ensure_notes_in_rels(&rels, kind).map_err(|e| e.to_string())?;
        if changed {
            pkg.set_part_string("word/_rels/document.xml.rels", &rels2);
        }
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
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_footnote_add(&mut pkg, para, anchor, after, text, endnote)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let out_rep = NoteAddCliReport {
        id: res.id,
        kind: res.kind,
        para_idx: res.para_idx,
        dry_run: save_rep.is_none(),
        destination: save_rep.as_ref().map(|s| s.destination.display().to_string()),
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&out_rep).map_err(|e| e.to_string())?
        );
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

pub fn apply_footnote_delete(
    pkg: &mut DocxPackage,
    id: u64,
    endnote: bool,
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
pub fn apply_footnote_delete(
    pkg: &mut DocxPackage,
    id: u64,
    endnote: bool,
) -> Result<(), String> {
    apply_footnote_delete_with_opts(pkg, id, endnote, false)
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
        destination: save_rep.as_ref().map(|s| s.destination.display().to_string()),
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&out_rep).map_err(|e| e.to_string())?
        );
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

pub fn cmd_link_list(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let rels_xml = if pkg.has_part("word/_rels/document.xml.rels") {
        pkg.read_part_string("word/_rels/document.xml.rels")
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
                h.r_id.as_deref().unwrap_or("-"),
                broken_tag,
                h.text,
                target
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
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_link_add(&mut pkg, para, anchor, target_text, url)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let out_rep = LinkAddCliReport {
        r_id: res.r_id,
        url: res.url,
        para_idx: res.para_idx,
        target_text: res.target_text,
        dry_run: save_rep.is_none(),
        destination: save_rep.as_ref().map(|s| s.destination.display().to_string()),
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&out_rep).map_err(|e| e.to_string())?
        );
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

#[derive(Debug, Serialize)]
pub struct LinkCheckReport {
    pub ok: bool,
    pub total: usize,
    pub broken_count: usize,
    pub broken: Vec<wordx_review::BrokenHyperlink>,
}

pub fn build_link_check_report(path: &Path) -> Result<LinkCheckReport, String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let rels_xml = if pkg.has_part("word/_rels/document.xml.rels") {
        pkg.read_part_string("word/_rels/document.xml.rels")
            .map_err(|e| e.to_string())?
    } else {
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#.to_string()
    };
    let all = list_hyperlinks(&doc_xml, &rels_xml).map_err(|e| e.to_string())?;
    let broken: Vec<BrokenHyperlink> = all
        .iter()
        .filter(|item| item.broken)
        .filter_map(|item| {
            let rid = item.r_id.as_ref()?;
            let reason = if rid.trim().is_empty() {
                "empty r:id attribute on <w:hyperlink>".to_string()
            } else if item.url.is_some() {
                format!("relationship '{rid}' has an empty Target")
            } else {
                format!("relationship '{rid}' missing from word/_rels/document.xml.rels")
            };
            Some(BrokenHyperlink {
                index: item.index,
                r_id: rid.clone(),
                text: item.text.clone(),
                para_idx: item.para_idx,
                reason,
            })
        })
        .collect();
    Ok(LinkCheckReport {
        ok: broken.is_empty(),
        total: all.len(),
        broken_count: broken.len(),
        broken,
    })
}

pub fn cmd_link_check(path: &Path, json_out: bool) -> Result<(), String> {
    let rep = build_link_check_report(path)?;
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
                b.index, b.r_id, b.text, b.reason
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
    let core_xml = if pkg.has_part("docProps/core.xml") {
        Some(
            pkg.read_part_string("docProps/core.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let app_xml = if pkg.has_part("docProps/app.xml") {
        Some(
            pkg.read_part_string("docProps/app.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    inspect_metadata(core_xml.as_deref(), app_xml.as_deref()).map_err(|e| e.to_string())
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
    let mut parts = Vec::new();
    for part in pkg.part_names() {
        let is_docpr_part = part == "word/document.xml"
            || ((part.starts_with("word/header") || part.starts_with("word/footer"))
                && part.ends_with(".xml"))
            || matches!(
                part.as_str(),
                "word/footnotes.xml" | "word/endnotes.xml" | "word/comments.xml"
            );
        if is_docpr_part {
            let xml = pkg.read_part_string(&part).map_err(|e| e.to_string())?;
            parts.push((part, xml));
        }
    }
    Ok(parts)
}

pub fn audit_package_media(pkg: &DocxPackage) -> Result<MediaAuditReport, String> {
    let sizes = pkg.part_sizes().map_err(|e| e.to_string())?;
    let media_parts: Vec<(String, u64)> = sizes
        .into_iter()
        .filter(|(name, _)| name.starts_with("word/media/"))
        .collect();

    let mut xml_owned: Vec<(String, String)> = Vec::new();
    let mut rels_owned: Vec<(String, String)> = Vec::new();

    for name in pkg.part_names() {
        if name.ends_with(".rels") {
            let xml = pkg.read_part_string(&name).map_err(|e| e.to_string())?;
            rels_owned.push((name, xml));
        } else if name.ends_with(".xml") && name != "[Content_Types].xml" {
            let xml = pkg.read_part_string(&name).map_err(|e| e.to_string())?;
            xml_owned.push((name, xml));
        }
    }

    let xml_refs: Vec<(&str, &str)> = xml_owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let rels_refs: Vec<(&str, &str)> = rels_owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    audit_media_references(&media_parts, &xml_refs, &rels_refs).map_err(|e| e.to_string())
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
    let mut rep = SanitizeReport::default();

    if pkg.has_part("docProps/core.xml") {
        let core_xml = pkg
            .read_part_string("docProps/core.xml")
            .map_err(|e| e.to_string())?;
        let (updated, cleared) = sanitize_core_xml(&core_xml).map_err(|e| e.to_string())?;
        if !cleared.is_empty() {
            pkg.set_part_string("docProps/core.xml", &updated);
            rep.core_fields_cleared = cleared;
        }
    }

    if pkg.has_part("docProps/app.xml") {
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
            let (updated_rels, removed) =
                prune_unused_media_rels_in_xml(&rels_xml, &orphan_ids).map_err(|e| e.to_string())?;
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
    pub dry_run: bool,
    pub destination: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_sanitize(
    input: &Path,
    output: Option<&Path>,
    inspect_only: bool,
    anonymize_authors: Option<&str>,
    strip_rsids: bool,
    prune_unused_media: bool,
    fix_docpr_ids: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    if inspect_only {
        let pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
        let rep = inspect_package_metadata(&pkg)?;
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
            );
        } else {
            println!(
                "Metadata (has_identifying_metadata={}): creator={:?}, last_modified_by={:?}, company={:?}, manager={:?}, template={:?}, keywords={:?}",
                rep.has_identifying_metadata,
                rep.creator,
                rep.last_modified_by,
                rep.company,
                rep.manager,
                rep.template,
                rep.keywords
            );
        }
        return Ok(());
    }

    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_sanitize_with_opts(
        &mut pkg,
        anonymize_authors,
        strip_rsids,
        prune_unused_media,
        fix_docpr_ids,
    )?;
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
        dry_run: save_rep.is_none(),
        destination: save_rep.as_ref().map(|s| s.destination.display().to_string()),
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&out_rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if out_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Sanitized package (core_cleared={:?}, app_cleared={:?}, authors_anonymized={}, rsids_removed={}, pruned_media={}, pruned_media_bytes={}, pruned_rels={}, docpr_ids_reassigned={}){}",
            out_rep.core_fields_cleared,
            out_rep.app_fields_cleared,
            out_rep.authors_anonymized,
            out_rep.rsids_removed,
            out_rep.pruned_media_parts.len(),
            out_rep.pruned_media_bytes,
            out_rep.pruned_rels,
            out_rep.docpr_ids_reassigned,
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
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp_pdf =
            std::env::temp_dir().join(format!("wordx-export-{}-{nanos}.pdf", std::process::id()));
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
                item.num_fmt.as_deref().unwrap_or("-"),
                item.text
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

pub fn parse_list_items_input(items_raw: &[String], delimiter: &str) -> Result<Vec<ListItemInput>, String> {
    let mut out = Vec::new();
    for chunk in items_raw {
        for piece in chunk.split(delimiter) {
            let trimmed = piece.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((lvl_str, txt)) = trimmed.split_once(':') {
                if let Ok(lvl) = lvl_str.trim().parse::<u8>() {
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
    }
    if out.is_empty() {
        return Err("must provide at least one non-empty list item".to_string());
    }
    Ok(out)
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
                || (s.starts_with('p') && s.len() > 1 && s[1..].chars().all(|c| c.is_ascii_digit()))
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
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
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
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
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
                meta.push(format!("id={id}"));
            }
            if let Some(tag) = item.tag.as_deref() {
                meta.push(format!("tag={tag}"));
            }
            if let Some(alias) = item.alias.as_deref() {
                meta.push(format!("alias={alias}"));
            }
            if item.locked {
                meta.push(format!(
                    "locked={}",
                    item.lock.as_deref().unwrap_or("true")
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
                item.idx, item.kind, meta_str, item.text_preview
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
            detail.idx, detail.kind, detail.locked, detail.has_data_binding, detail.text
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
        destination: save_rep.map(|s| s.destination.display().to_string()),
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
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

pub fn cmd_bookmark_list(path: &Path, include_internal: bool, json_out: bool) -> Result<(), String> {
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
                bm.id, bm.name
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
        destination: save_rep.map(|s| s.destination.display().to_string()),
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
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
        destination: save_rep.map(|s| s.destination.display().to_string()),
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_prunes_unused_media_rels_and_fixes_duplicate_docpr_ids() {
        let empty_zip: Vec<u8> = b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00".to_vec();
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
        assert!(wordx_review::find_duplicate_docpr_ids(&refs).unwrap().is_empty());
    }
}
