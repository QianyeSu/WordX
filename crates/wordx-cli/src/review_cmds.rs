use std::path::Path;

use serde::Serialize;
use wordx_pkg::DocxPackage;
use wordx_review::{
    AcceptReport, DiffReport, RejectReport, RevisionFilter, accept_revisions, diff_documents,
    list_revisions, reject_all_revisions, reject_revisions, resolve_comment,
};
use wordx_span::DocumentIndex;

use crate::commands::{CommitOptions, commit_package};

pub fn cmd_review_list(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let items = list_revisions(&doc_xml, &idx);

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&items).map_err(|e| e.to_string())?
        );
    } else if items.is_empty() {
        println!("No Track Changes revisions found.");
    } else {
        println!("Found {} revision(s):", items.len());
        for item in &items {
            let loc = item
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            let parent = item
                .parent_id
                .as_deref()
                .map(|pid| format!(" parent=#{pid}"))
                .unwrap_or_default();
            println!(
                "  [#{} | {} | {} | {} | {}{}] {}",
                item.id, item.kind, loc, item.author, item.date, parent, item.text
            );
        }
    }
    Ok(())
}

pub fn apply_review_accept(
    pkg: &mut DocxPackage,
    ids: Vec<String>,
    author: Option<String>,
) -> Result<AcceptReport, String> {
    let filter = RevisionFilter { ids, author };
    if filter.is_empty() {
        return Err(
            "specify at least one of --id <ID> or --author <AUTHOR> (or use 'review accept-all')"
                .to_string(),
        );
    }
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let (updated, rep) = accept_revisions(&doc_xml, &idx, &filter).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok(rep)
}

pub fn cmd_review_accept(
    input: &Path,
    output: Option<&Path>,
    ids: Vec<String>,
    author: Option<String>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_review_accept(&mut pkg, ids, author)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if save_rep.is_some() { "[OK]" } else { "[DRY-RUN]" };
        println!(
            "{prefix} Accepted {} <w:ins>, removed {} <w:del>, {} prop changes; hazards={}",
            rep.ins_unwrapped,
            rep.del_removed,
            rep.prop_changes_removed,
            rep.hazards.len()
        );
        for h in &rep.hazards {
            let p = h
                .para_idx
                .map(|i| format!("p{i}"))
                .unwrap_or_else(|| "doc".to_string());
            println!("  [{}] ({p}): {} | {}", h.code, h.message, h.snippet);
        }
        if let Some(sr) = save_rep {
            println!("  -> Written to {}", sr.destination.display());
        }
    }
    Ok(())
}

pub fn apply_review_reject(
    pkg: &mut DocxPackage,
    ids: Vec<String>,
    author: Option<String>,
    reject_all: bool,
) -> Result<RejectReport, String> {
    let filter = RevisionFilter { ids, author };
    if !reject_all && filter.is_empty() {
        return Err("specify --id <ID>, --author <AUTHOR>, or --all".to_string());
    }
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let (updated, rep) = if reject_all && filter.is_empty() {
        reject_all_revisions(&doc_xml, &idx)
    } else {
        reject_revisions(&doc_xml, &idx, &filter, reject_all)
    }
    .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok(rep)
}

pub fn cmd_review_reject_all(
    input: &Path,
    output: Option<&Path>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    cmd_review_reject(input, output, Vec::new(), None, true, commit, json_out)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_review_reject(
    input: &Path,
    output: Option<&Path>,
    ids: Vec<String>,
    author: Option<String>,
    reject_all: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_review_reject(&mut pkg, ids, author, reject_all)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if save_rep.is_some() { "[OK]" } else { "[DRY-RUN]" };
        println!(
            "{prefix} Rejected {} <w:ins> (removed), restored {} <w:del>, {} prop changes; hazards={}",
            rep.ins_removed,
            rep.del_restored,
            rep.prop_changes_removed,
            rep.hazards.len()
        );
        for h in &rep.hazards {
            let p = h
                .para_idx
                .map(|i| format!("p{i}"))
                .unwrap_or_else(|| "doc".to_string());
            println!("  [{}] ({p}): {} | {}", h.code, h.message, h.snippet);
        }
        if let Some(sr) = save_rep {
            println!("  -> Written to {}", sr.destination.display());
        }
    }
    Ok(())
}

pub fn apply_diff(
    old_pkg: &mut DocxPackage,
    new_path: &Path,
    author: &str,
    date_iso: Option<&str>,
) -> Result<DiffReport, String> {
    let old_doc_xml = old_pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let new_pkg = DocxPackage::open(new_path).map_err(|e| e.to_string())?;
    let new_doc_xml = new_pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let (updated, rep) =
        diff_documents(&old_doc_xml, &new_doc_xml, author, date_iso).map_err(|e| e.to_string())?;
    old_pkg.set_part_string("word/document.xml", &updated);
    Ok(rep)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_diff(
    old_path: &Path,
    new_path: &Path,
    output: &Path,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let mut pkg = DocxPackage::open(old_path).map_err(|e| e.to_string())?;
    let rep = apply_diff(&mut pkg, new_path, author, None)?;
    let has_changes = rep.insertions > 0 || rep.deletions > 0;
    let save_rep = commit_package(&mut pkg, old_path, output, has_changes, commit)?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] Diffed {} -> {} (unchanged={}, modified={}, inserted={}, deleted={}, +{} <w:ins>, -{} <w:del>) -> {}",
            old_path.display(),
            new_path.display(),
            rep.paragraphs_unchanged,
            rep.paragraphs_modified,
            rep.paragraphs_inserted,
            rep.paragraphs_deleted,
            rep.insertions,
            rep.deletions,
            sr.destination.display()
        );
    } else {
        println!(
            "[DRY-RUN] Diff summary: unchanged={}, modified={}, inserted={}, deleted={}, +{} <w:ins>, -{} <w:del>.",
            rep.paragraphs_unchanged,
            rep.paragraphs_modified,
            rep.paragraphs_inserted,
            rep.paragraphs_deleted,
            rep.insertions,
            rep.deletions
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct CommentResolveReport {
    pub comment_id: String,
    pub done: bool,
    pub changed: bool,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn apply_comments_resolve(
    pkg: &mut DocxPackage,
    comment_id: &str,
    done: bool,
) -> Result<bool, String> {
    if !pkg.has_part("word/comments.xml") {
        return Err("document has no word/comments.xml".to_string());
    }
    if !pkg.has_part("word/commentsExtended.xml") {
        return Err("document has no word/commentsExtended.xml".to_string());
    }
    let comments_xml = pkg
        .read_part_string("word/comments.xml")
        .map_err(|e| e.to_string())?;
    let ext_xml = pkg
        .read_part_string("word/commentsExtended.xml")
        .map_err(|e| e.to_string())?;
    let (updated_ext, changed) =
        resolve_comment(&comments_xml, &ext_xml, comment_id, done).map_err(|e| e.to_string())?;
    if changed {
        pkg.set_part_string("word/commentsExtended.xml", &updated_ext);
    }
    Ok(changed)
}

pub fn cmd_comments_resolve(
    input: &Path,
    output: Option<&Path>,
    comment_id: &str,
    reopen: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let done = !reopen;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let changed = apply_comments_resolve(&mut pkg, comment_id, done)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    let out_rep = CommentResolveReport {
        comment_id: comment_id.to_string(),
        done,
        changed,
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
        let state = if done { "resolved" } else { "reopened" };
        println!(
            "{prefix} Comment #{comment_id} {state} (changed={changed}){}",
            out_rep
                .destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}
