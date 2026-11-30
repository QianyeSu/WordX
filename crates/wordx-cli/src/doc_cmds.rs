use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use wordx_bridge::{render_pdf_pages, select_bridge};
use wordx_pkg::DocxPackage;
use wordx_review::{
    AddHyperlinkResult, AddNoteResult, BrokenHyperlink, ListItemInput, ListKind, MetadataReport,
    NoteKind, ParaSelector, SanitizeReport, add_hyperlink, add_list_items, add_note,
    anonymize_authors_in_xml, delete_note, ensure_notes_in_content_types, ensure_notes_in_rels,
    inspect_metadata, list_hyperlinks, list_notes, list_numbered_paragraphs, sanitize_app_xml,
    sanitize_core_xml, strip_rsids_in_xml,
};

use crate::commands::{CommitOptions, commit_package};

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
    let (updated_doc, updated_notes) =
        delete_note(&doc_xml, &notes_xml, id, kind).map_err(|e| e.to_string())?;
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
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    apply_footnote_delete(&mut pkg, id, endnote)?;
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

pub fn apply_sanitize(
    pkg: &mut DocxPackage,
    anonymize_authors: Option<&str>,
    strip_rsids: bool,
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

    Ok(rep)
}

#[derive(Debug, Serialize)]
pub struct SanitizeCliReport {
    pub core_fields_cleared: Vec<String>,
    pub app_fields_cleared: Vec<String>,
    pub authors_anonymized: usize,
    pub rsids_removed: usize,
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
    let rep = apply_sanitize(&mut pkg, anonymize_authors, strip_rsids)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let out_rep = SanitizeCliReport {
        core_fields_cleared: rep.core_fields_cleared,
        app_fields_cleared: rep.app_fields_cleared,
        authors_anonymized: rep.authors_anonymized,
        rsids_removed: rep.rsids_removed,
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
            "{prefix} Sanitized metadata (core_cleared={:?}, app_cleared={:?}, authors_anonymized={}, rsids_removed={}){}",
            out_rep.core_fields_cleared,
            out_rep.app_fields_cleared,
            out_rep.authors_anonymized,
            out_rep.rsids_removed,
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

    let res = add_list_items(
        &doc_xml,
        existing_numbering.as_deref(),
        &ct_xml,
        &rels_xml,
        after_sel.as_ref(),
        items,
        kind,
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
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let items = parse_list_items_input(items_raw, delimiter)?;
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let (res, kind) = apply_list_add(&mut pkg, kind_raw, after, &items)?;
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
