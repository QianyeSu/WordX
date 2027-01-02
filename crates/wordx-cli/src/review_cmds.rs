use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::Serialize;
use wordx_pkg::{DocxPackage, sha256_file_hex};
use wordx_review::accept::{
    accept_revisions_in_parts, is_review_xml_part, list_revisions_in_parts,
    reject_revisions_in_parts, strip_comments_in_parts, summarize_revisions_in_parts,
};
use wordx_review::{
    AcceptReport, CommentExportFormat, CommentExportOptions, CommentExportReport, DiffReport,
    ExportCleanOptions, ExportCleanReport, MergeFeedbackOptions, MergeFeedbackReport, RejectReport,
    RevisionEntry, RevisionFilter, RevisionSummaryReport, ScopeQuery, accept_all_revisions,
    diff_documents, export_comments_threads, format_revision_summary_markdown,
    merge_coauthor_feedback, parse_comment_export_format, resolve_comment,
    scan_and_clean_review_colors, strip_comment_entries_from_content_types,
    strip_comment_entries_from_rels, strip_hidden_text_in_xml,
};
use wordx_span::DocumentIndex;

use crate::commands::{CommitOptions, PkgStore, commit_package, natural_part_sort_key};
use crate::output::{
    WriteHashes, emit_write_json, emit_write_json_with_hashes, escape_terminal_multiline,
    escape_terminal_text,
};

fn normalize_review_part_arg(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('/');
    if trimmed.eq_ignore_ascii_case("body") || trimmed.eq_ignore_ascii_case("document") {
        return "word/document.xml".to_string();
    }
    if trimmed.starts_with("word/") {
        return trimmed.to_string();
    }
    let with_ext = if trimmed.ends_with(".xml") {
        trimmed.to_string()
    } else {
        format!("{trimmed}.xml")
    };
    format!("word/{with_ext}")
}

/// Discovers reviewable XML parts (`word/document.xml`, `word/footnotes.xml`, `word/endnotes.xml`,
/// `word/header*.xml`, `word/footer*.xml`) present in `pkg`, optionally narrowed by `part_filter`.
pub fn collect_review_part_names(
    pkg: &DocxPackage,
    part_filter: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut parts = Vec::new();
    for fixed in [
        "word/document.xml",
        "word/footnotes.xml",
        "word/endnotes.xml",
    ] {
        if pkg.has_part(fixed) {
            parts.push(fixed.to_string());
        }
    }
    let mut hf_parts: Vec<String> = pkg
        .part_names()
        .into_iter()
        .filter(|p| {
            (p.starts_with("word/header") || p.starts_with("word/footer")) && p.ends_with(".xml")
        })
        .collect();
    hf_parts.sort_by(|a, b| natural_part_sort_key(a).cmp(&natural_part_sort_key(b)));
    parts.extend(hf_parts);

    if let Some(raw) = part_filter.map(str::trim).filter(|s| !s.is_empty()) {
        if raw.eq_ignore_ascii_case("all") || raw == "*" {
            return Ok(parts);
        }
        let target = normalize_review_part_arg(raw);
        if !is_review_xml_part(&target) {
            return Err(format!(
                "unsupported review part '{raw}' (expected document.xml, footnotes.xml, endnotes.xml, header*.xml, or footer*.xml)"
            ));
        }
        if !parts.iter().any(|p| p == &target) {
            return Err(format!(
                "review part '{target}' not found in package (available: {})",
                parts.join(", ")
            ));
        }
        return Ok(vec![target]);
    }

    if parts.is_empty() {
        return Err("missing required OOXML part: word/document.xml".to_string());
    }
    Ok(parts)
}

fn read_review_parts_owned(
    pkg: &DocxPackage,
    part_filter: Option<&str>,
) -> Result<Vec<(String, String)>, String> {
    Ok(read_review_parts_with_predecoded(pkg, part_filter, None)?
        .into_iter()
        .map(|(name, xml)| (name, xml.into_owned()))
        .collect())
}

fn read_review_parts_with_predecoded<'a>(
    pkg: &DocxPackage,
    part_filter: Option<&str>,
    predecoded_doc_xml: Option<&'a str>,
) -> Result<Vec<(String, Cow<'a, str>)>, String> {
    let part_names = collect_review_part_names(pkg, part_filter)?;
    let refs: Vec<&str> = part_names
        .iter()
        .map(String::as_str)
        .filter(|&n| !(predecoded_doc_xml.is_some() && n == "word/document.xml"))
        .collect();
    let mut batch = if refs.is_empty() {
        std::collections::BTreeMap::new()
    } else {
        pkg.read_parts_batch_strings(&refs)
            .map_err(|e| e.to_string())?
    };
    let mut out = Vec::with_capacity(part_names.len());
    for name in part_names {
        if name == "word/document.xml"
            && let Some(doc_xml) = predecoded_doc_xml
        {
            out.push((name, Cow::Borrowed(doc_xml)));
            continue;
        }
        let xml = batch
            .remove(&name)
            .ok_or_else(|| format!("missing OOXML part: {name}"))?;
        out.push((name, Cow::Owned(xml)));
    }
    Ok(out)
}

#[allow(dead_code)]
pub fn apply_review_list_with_part(
    pkg: &DocxPackage,
    part: Option<&str>,
) -> Result<Vec<RevisionEntry>, String> {
    apply_review_list_with_scope_predecoded(pkg, part, &ScopeQuery::default(), None)
}

pub fn apply_review_list_with_part_predecoded(
    pkg: &DocxPackage,
    part: Option<&str>,
    predecoded_doc: Option<(&str, &DocumentIndex)>,
) -> Result<Vec<RevisionEntry>, String> {
    apply_review_list_with_scope_predecoded(pkg, part, &ScopeQuery::default(), predecoded_doc)
}

pub fn apply_review_list_with_scope(
    pkg: &DocxPackage,
    part: Option<&str>,
    scope: &ScopeQuery,
) -> Result<Vec<RevisionEntry>, String> {
    apply_review_list_with_scope_predecoded(pkg, part, scope, None)
}

pub fn apply_review_list_with_scope_predecoded(
    pkg: &DocxPackage,
    part: Option<&str>,
    scope: &ScopeQuery,
    predecoded_doc: Option<(&str, &DocumentIndex)>,
) -> Result<Vec<RevisionEntry>, String> {
    let predecoded_doc_xml = predecoded_doc.map(|(xml, _)| xml);
    let predecoded_doc_idx = predecoded_doc.map(|(_, idx)| idx);
    let owned = read_review_parts_with_predecoded(pkg, part, predecoded_doc_xml)?;
    let refs: Vec<(&str, &str)> = owned
        .iter()
        .map(|(n, x)| (n.as_str(), x.as_ref()))
        .collect();
    let mut items = list_revisions_in_parts(&refs).map_err(|e| e.to_string())?;
    if !scope.is_empty() {
        let styles_xml = if pkg.has_part("word/styles.xml") {
            pkg.read_part_string("word/styles.xml").ok()
        } else {
            None
        };
        let explicit_all = part
            .map(str::trim)
            .is_some_and(|p| p.eq_ignore_ascii_case("all") || p == "*");
        if owned.len() == 1 {
            let target_part = owned[0].0.as_str();
            let target_xml = owned[0].1.as_ref();
            let owned_idx: DocumentIndex;
            let idx = if target_part == "word/document.xml"
                && let Some(cached_idx) = predecoded_doc_idx
            {
                cached_idx
            } else {
                owned_idx = if target_part == "word/document.xml" {
                    crate::commands::parse_doc_index_counted(target_xml)?
                } else {
                    DocumentIndex::parse(target_xml).map_err(|e| e.to_string())?
                };
                &owned_idx
            };
            let allowed: BTreeSet<usize> = scope
                .resolve(target_xml, styles_xml.as_deref(), idx)
                .map_err(|e| e.to_string())?
                .into_iter()
                .collect();
            items.retain(|item| item.para_idx.is_some_and(|p| allowed.contains(&p)));
        } else if explicit_all {
            let mut allowed_by_part: std::collections::HashMap<String, BTreeSet<usize>> =
                std::collections::HashMap::new();
            let mut any_resolved = false;
            let mut first_err: Option<String> = None;
            for (part_name, part_xml) in &owned {
                let owned_idx: DocumentIndex;
                let idx = if part_name == "word/document.xml"
                    && let Some(cached_idx) = predecoded_doc_idx
                {
                    cached_idx
                } else {
                    owned_idx = if part_name == "word/document.xml" {
                        crate::commands::parse_doc_index_counted(part_xml.as_ref())?
                    } else {
                        DocumentIndex::parse(part_xml.as_ref()).map_err(|e| e.to_string())?
                    };
                    &owned_idx
                };
                match scope.resolve(part_xml.as_ref(), styles_xml.as_deref(), idx) {
                    Ok(indices) => {
                        any_resolved = true;
                        allowed_by_part.insert(part_name.clone(), indices.into_iter().collect());
                    }
                    Err(e) => {
                        if first_err.is_none() {
                            first_err = Some(e.to_string());
                        }
                    }
                }
            }
            if !any_resolved && let Some(err) = first_err {
                return Err(err);
            }
            items.retain(|item| {
                let part_key = item.part.as_deref().unwrap_or("word/document.xml");
                allowed_by_part
                    .get(part_key)
                    .is_some_and(|set| item.para_idx.is_some_and(|p| set.contains(&p)))
            });
        } else {
            let (target_part, target_xml) = owned
                .iter()
                .find(|(n, _)| n == "word/document.xml")
                .map(|(n, x)| (n.as_str(), x.as_ref()))
                .ok_or_else(|| "missing required OOXML part: word/document.xml".to_string())?;
            let owned_idx: DocumentIndex;
            let idx = match predecoded_doc_idx {
                Some(cached_idx) => cached_idx,
                None => {
                    owned_idx = crate::commands::parse_doc_index_counted(target_xml)?;
                    &owned_idx
                }
            };
            let allowed: BTreeSet<usize> = scope
                .resolve(target_xml, styles_xml.as_deref(), idx)
                .map_err(|e| e.to_string())?
                .into_iter()
                .collect();
            items.retain(|item| {
                item.part.as_deref().is_none_or(|p| p == target_part)
                    && item.para_idx.is_some_and(|p| allowed.contains(&p))
            });
        }
    }
    Ok(items)
}

pub fn cmd_review_list_with_scope(
    path: &Path,
    part: Option<&str>,
    scope: &ScopeQuery,
    json_out: bool,
) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let items = apply_review_list_with_scope(&pkg, part, scope)?;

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
            let p_loc = item
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            let loc = match item.part.as_deref() {
                None | Some("word/document.xml") => p_loc,
                Some(part_name) => format!("{part_name}:{p_loc}"),
            };
            let parent = item
                .parent_id
                .as_deref()
                .map(|pid| format!(" parent=#{pid}"))
                .unwrap_or_default();
            println!(
                "  [#{} | {} | {} | {} | {}{}] {}",
                escape_terminal_text(&item.id),
                item.kind,
                escape_terminal_text(&loc),
                escape_terminal_text(&item.author),
                escape_terminal_text(&item.date),
                escape_terminal_text(&parent),
                escape_terminal_text(&item.text)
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
    apply_review_accept_with_part(pkg, ids, author, None)
}

pub fn apply_review_accept_with_part(
    pkg: &mut DocxPackage,
    ids: Vec<String>,
    author: Option<String>,
    part: Option<&str>,
) -> Result<AcceptReport, String> {
    let filter = RevisionFilter { ids, author };
    if filter.is_empty() {
        return Err(
            "specify at least one of --id <ID> or --author <AUTHOR> (or use 'review accept-all')"
                .to_string(),
        );
    }
    let owned = read_review_parts_owned(pkg, part)?;
    let refs: Vec<(&str, &str)> = owned
        .iter()
        .map(|(n, x)| (n.as_str(), x.as_str()))
        .collect();
    let (changed_parts, rep) =
        accept_revisions_in_parts(&refs, &filter).map_err(|e| e.to_string())?;
    for (part_name, updated_xml) in changed_parts {
        pkg.set_part_string(&part_name, &updated_xml);
    }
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
    cmd_review_accept_with_part(input, output, ids, author, None, commit, json_out)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_review_accept_with_part(
    input: &Path,
    output: Option<&Path>,
    ids: Vec<String>,
    author: Option<String>,
    part: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_review_accept_with_part(&mut pkg, ids, author, part)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if save_rep.is_some() {
            "[OK]"
        } else {
            "[DRY-RUN]"
        };
        let parts_note = if rep.parts_updated.is_empty() {
            String::new()
        } else {
            format!(" across [{}]", rep.parts_updated.join(", "))
        };
        println!(
            "{prefix} Accepted {} <w:ins>, removed {} <w:del>, {} prop changes (merged {} para breaks){parts_note}; hazards={}",
            rep.ins_unwrapped,
            rep.del_removed,
            rep.prop_changes_removed,
            rep.para_breaks_merged,
            rep.hazards.len()
        );
        for h in &rep.hazards {
            let p = h
                .para_idx
                .map(|i| format!("p{i}"))
                .unwrap_or_else(|| "doc".to_string());
            println!(
                "  [{}] ({p}): {} | {}",
                h.code,
                escape_terminal_text(&h.message),
                escape_terminal_text(&h.snippet)
            );
        }
        if let Some(sr) = save_rep {
            println!(
                "  -> Written to {}",
                escape_terminal_text(&sr.destination.display().to_string())
            );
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
    apply_review_reject_with_part(pkg, ids, author, reject_all, None)
}

pub fn apply_review_reject_with_part(
    pkg: &mut DocxPackage,
    ids: Vec<String>,
    author: Option<String>,
    reject_all: bool,
    part: Option<&str>,
) -> Result<RejectReport, String> {
    let filter = RevisionFilter { ids, author };
    if !reject_all && filter.is_empty() {
        return Err("specify --id <ID>, --author <AUTHOR>, or --all".to_string());
    }
    let owned = read_review_parts_owned(pkg, part)?;
    let refs: Vec<(&str, &str)> = owned
        .iter()
        .map(|(n, x)| (n.as_str(), x.as_str()))
        .collect();
    let (changed_parts, rep) =
        reject_revisions_in_parts(&refs, &filter, reject_all).map_err(|e| e.to_string())?;
    for (part_name, updated_xml) in changed_parts {
        pkg.set_part_string(&part_name, &updated_xml);
    }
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
    cmd_review_reject_with_part(
        input, output, ids, author, reject_all, None, commit, json_out,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_review_reject_with_part(
    input: &Path,
    output: Option<&Path>,
    ids: Vec<String>,
    author: Option<String>,
    reject_all: bool,
    part: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_review_reject_with_part(&mut pkg, ids, author, reject_all, part)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if save_rep.is_some() {
            "[OK]"
        } else {
            "[DRY-RUN]"
        };
        let parts_note = if rep.parts_updated.is_empty() {
            String::new()
        } else {
            format!(" across [{}]", rep.parts_updated.join(", "))
        };
        println!(
            "{prefix} Rejected {} <w:ins> (removed), restored {} <w:del>, {} prop changes{parts_note}; hazards={}",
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
            println!(
                "  [{}] ({p}): {} | {}",
                h.code,
                escape_terminal_text(&h.message),
                escape_terminal_text(&h.snippet)
            );
        }
        if let Some(sr) = save_rep {
            println!(
                "  -> Written to {}",
                escape_terminal_text(&sr.destination.display().to_string())
            );
        }
    }
    Ok(())
}

/// Strips comment markers/references across all reviewable parts (or a specific `--part`),
/// and removes `word/comments*.xml` parts, relationships, and `[Content_Types].xml` overrides
/// when stripping across the entire package.
pub fn strip_comments_in_package_parts(
    pkg: &mut DocxPackage,
    part: Option<&str>,
) -> Result<usize, String> {
    let owned = read_review_parts_owned(pkg, part)?;
    let refs: Vec<(&str, &str)> = owned
        .iter()
        .map(|(n, x)| (n.as_str(), x.as_str()))
        .collect();
    let (changed_parts, stripped) = strip_comments_in_parts(&refs).map_err(|e| e.to_string())?;
    for (part_name, updated_xml) in changed_parts {
        pkg.set_part_string(&part_name, &updated_xml);
    }

    let full_strip = part
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none_or(|s| s.eq_ignore_ascii_case("all") || s == "*");
    if full_strip {
        let comment_parts: Vec<String> = pkg
            .part_names()
            .into_iter()
            .filter(|p| p.starts_with("word/comments") && p.ends_with(".xml"))
            .collect();
        for p in comment_parts {
            pkg.remove_part(&p);
        }
        if pkg.has_part("word/_rels/document.xml.rels") {
            let rels = pkg
                .read_part_string("word/_rels/document.xml.rels")
                .map_err(|e| e.to_string())?;
            let new_rels = strip_comment_entries_from_rels(&rels).map_err(|e| e.to_string())?;
            pkg.set_part_string("word/_rels/document.xml.rels", &new_rels);
        }
        if pkg.has_part("[Content_Types].xml") {
            let ct = pkg
                .read_part_string("[Content_Types].xml")
                .map_err(|e| e.to_string())?;
            let new_ct =
                strip_comment_entries_from_content_types(&ct).map_err(|e| e.to_string())?;
            pkg.set_part_string("[Content_Types].xml", &new_ct);
        }
    }

    Ok(stripped)
}

/// Accepts all Track Changes across all reviewable parts (or a specific `--part`),
/// optionally stripping comments across all parts as well.
pub fn apply_review_accept_all_with_part(
    pkg: &mut DocxPackage,
    strip_comments: bool,
    part: Option<&str>,
) -> Result<AcceptReport, String> {
    let owned = read_review_parts_owned(pkg, part)?;
    let refs: Vec<(&str, &str)> = owned
        .iter()
        .map(|(n, x)| (n.as_str(), x.as_str()))
        .collect();
    let (changed_parts, mut rep) =
        accept_revisions_in_parts(&refs, &RevisionFilter::default()).map_err(|e| e.to_string())?;
    for (part_name, updated_xml) in changed_parts {
        pkg.set_part_string(&part_name, &updated_xml);
    }
    if strip_comments {
        rep.comments_stripped = strip_comments_in_package_parts(pkg, part)?;
    }
    Ok(rep)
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
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(old_path).map_err(|e| e.to_string())?;
    let rep = apply_diff(&mut pkg, new_path, author, None)?;
    let has_changes = rep.insertions > 0 || rep.deletions > 0;
    let save_rep = commit_package(&mut pkg, old_path, output, has_changes, commit)?;

    if json_out {
        emit_write_json(&rep, output, dry_run, save_rep.as_ref())?;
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
    let dry_run = commit.dry_run;
    let done = !reopen;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let changed = apply_comments_resolve(&mut pkg, comment_id, done)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    let out_rep = CommentResolveReport {
        comment_id: comment_id.to_string(),
        done,
        changed,
        dry_run: save_rep.is_none(),
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };

    if json_out {
        emit_write_json(&out_rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let state = if done { "resolved" } else { "reopened" };
        println!(
            "{prefix} Comment #{} {state} (changed={changed}){}",
            escape_terminal_text(comment_id),
            out_rep
                .destination
                .as_deref()
                .map(|d| format!(" -> {}", escape_terminal_text(d)))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn apply_comments_export(
    pkg: &DocxPackage,
    opts: &CommentExportOptions,
) -> Result<CommentExportReport, String> {
    let mut wanted = vec!["word/document.xml"];
    if pkg.has_part("word/comments.xml") {
        wanted.push("word/comments.xml");
    }
    if pkg.has_part("word/commentsExtended.xml") {
        wanted.push("word/commentsExtended.xml");
    }
    let batch = pkg
        .read_parts_batch_strings(&wanted)
        .map_err(|e| e.to_string())?;
    let doc_xml = batch
        .get("word/document.xml")
        .ok_or_else(|| "missing required OOXML part: word/document.xml".to_string())?;
    let comments_xml = batch.get("word/comments.xml").map(String::as_str);
    let comments_ext = batch.get("word/commentsExtended.xml").map(String::as_str);
    export_comments_threads(doc_xml, comments_xml, comments_ext, opts).map_err(|e| e.to_string())
}

pub fn cmd_comments_export(
    path: &Path,
    format_raw: Option<&str>,
    include_resolved: bool,
    author: Option<&str>,
    output: Option<&Path>,
    json_out: bool,
) -> Result<(), String> {
    let format = match format_raw {
        Some(raw) => parse_comment_export_format(raw).map_err(|e| e.to_string())?,
        None if json_out => CommentExportFormat::Json,
        None => CommentExportFormat::Md,
    };
    let opts = CommentExportOptions {
        format,
        include_resolved,
        author: author.map(ToString::to_string),
    };
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let rep = apply_comments_export(&pkg, &opts)?;

    if let Some(out_path) = output {
        std::fs::write(out_path, &rep.rendered).map_err(|e| e.to_string())?;
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
            );
        } else {
            println!(
                "[OK] Exported {} comment thread(s) ({} comment(s)) -> {}",
                rep.total_threads,
                rep.total_comments,
                out_path.display()
            );
        }
    } else if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let safe = escape_terminal_multiline(&rep.rendered);
        if crate::output::write_stdout_str(&safe).map_err(|e| format!("stdout write error: {e}"))?
            && !rep.rendered.ends_with('\n')
        {
            crate::output::write_stdout_line("").map_err(|e| format!("stdout write error: {e}"))?;
        }
    }
    Ok(())
}

#[allow(dead_code)]
pub fn apply_review_summary(
    pkg: &DocxPackage,
    author: Option<&str>,
) -> Result<RevisionSummaryReport, String> {
    apply_review_summary_with_part(pkg, author, None)
}

pub fn apply_review_summary_with_part(
    pkg: &DocxPackage,
    author: Option<&str>,
    part: Option<&str>,
) -> Result<RevisionSummaryReport, String> {
    apply_review_summary_with_part_predecoded(pkg, author, part, None)
}

pub fn apply_review_summary_with_part_predecoded(
    pkg: &DocxPackage,
    author: Option<&str>,
    part: Option<&str>,
    predecoded_doc_xml: Option<&str>,
) -> Result<RevisionSummaryReport, String> {
    let owned = read_review_parts_with_predecoded(pkg, part, predecoded_doc_xml)?;
    let refs: Vec<(&str, &str)> = owned
        .iter()
        .map(|(n, x)| (n.as_str(), x.as_ref()))
        .collect();
    summarize_revisions_in_parts(&refs, author).map_err(|e| e.to_string())
}

pub fn cmd_review_summary(
    path: &Path,
    author: Option<&str>,
    format_raw: Option<&str>,
    json_out: bool,
) -> Result<(), String> {
    cmd_review_summary_with_part(path, author, format_raw, None, json_out)
}

pub fn cmd_review_summary_with_part(
    path: &Path,
    author: Option<&str>,
    format_raw: Option<&str>,
    part: Option<&str>,
    json_out: bool,
) -> Result<(), String> {
    let fmt = format_raw
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| {
            if json_out {
                "json".to_string()
            } else {
                "md".to_string()
            }
        });
    if !matches!(fmt.as_str(), "md" | "markdown" | "json") {
        return Err(format!(
            "unknown review summary format '{fmt}' (expected md|json)"
        ));
    }
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let rep = apply_review_summary_with_part(&pkg, author, part)?;
    if json_out || fmt == "json" {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let md = format_revision_summary_markdown(&rep);
        let safe = escape_terminal_multiline(&md);
        crate::output::write_stdout_str(&safe).map_err(|e| format!("stdout write error: {e}"))?;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct MergeFeedbackCliReport {
    #[serde(flatten)]
    pub report: MergeFeedbackReport,
    pub dry_run: bool,
    pub destination: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn apply_review_merge_feedback(
    base: &Path,
    into: &Path,
    from: &Path,
    output: &Path,
    comments_only: bool,
    commit: CommitOptions,
) -> Result<MergeFeedbackCliReport, String> {
    apply_review_merge_feedback_with_hashes(base, into, from, output, comments_only, commit)
        .map(|(rep, _)| rep)
}

#[allow(clippy::too_many_arguments)]
fn apply_review_merge_feedback_with_hashes(
    base: &Path,
    into: &Path,
    from: &Path,
    output: &Path,
    comments_only: bool,
    commit: CommitOptions,
) -> Result<(MergeFeedbackCliReport, WriteHashes), String> {
    let mut commit_for_save = commit.clone();
    if let Some(ref expected) = commit.expected_sha256 {
        let expected_norm = expected.trim().to_ascii_lowercase();
        if !output.exists() && into != output {
            let actual = wordx_pkg::sha256_file_hex(into).map_err(|e| e.to_string())?;
            if actual != expected_norm {
                return Err(format!(
                    "concurrent modification detected (CONFLICT_SHA256) on '{}': expected sha256 '{expected_norm}', actual '{actual}'",
                    into.display()
                ));
            }
            commit_for_save.expected_sha256 = None;
        } else if commit.dry_run {
            let target = if output.exists() { output } else { into };
            let actual = wordx_pkg::sha256_file_hex(target).map_err(|e| e.to_string())?;
            if actual != expected_norm {
                return Err(format!(
                    "concurrent modification detected (CONFLICT_SHA256) on '{}': expected sha256 '{expected_norm}', actual '{actual}'",
                    target.display()
                ));
            }
        }
    }

    let dry_run = commit.dry_run;
    let base_pkg = DocxPackage::open(base).map_err(|e| e.to_string())?;
    let mut into_pkg = DocxPackage::open(into).map_err(|e| e.to_string())?;
    let from_pkg = DocxPackage::open(from).map_err(|e| e.to_string())?;

    let rep = {
        let base_store = PkgStore(&base_pkg);
        let from_store = PkgStore(&from_pkg);
        let mut into_store = PkgStore(&mut into_pkg);
        merge_coauthor_feedback(
            &base_store,
            &mut into_store,
            &from_store,
            &MergeFeedbackOptions { comments_only },
        )
        .map_err(|e| e.to_string())?
    };

    let save_rep = commit_package(&mut into_pkg, into, output, false, commit_for_save)?;
    let hashes = WriteHashes::from_commit(output, dry_run, save_rep.as_ref());
    Ok((
        MergeFeedbackCliReport {
            report: rep,
            dry_run,
            destination: save_rep.map(|r| r.destination.display().to_string()),
        },
        hashes,
    ))
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_review_merge_feedback(
    base: &Path,
    into: &Path,
    from: &Path,
    output: &Path,
    comments_only: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let (cli_rep, hashes) =
        apply_review_merge_feedback_with_hashes(base, into, from, output, comments_only, commit)?;
    if json_out {
        emit_write_json_with_hashes(&cli_rep, &hashes)?;
    } else {
        let prefix = if cli_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let dest = cli_rep
            .destination
            .as_deref()
            .map(|d| format!(" -> {}", escape_terminal_text(d)))
            .unwrap_or_default();
        println!(
            "{prefix} Merged feedback: {} paragraph(s) merged, {} conflict(s), {} comment(s) imported ({} duplicate skipped){dest}",
            cli_rep.report.merged_paragraphs,
            cli_rep.report.conflicts.len(),
            cli_rep.report.comments_imported,
            cli_rep.report.comments_skipped_duplicate
        );
        for c in &cli_rep.report.conflicts {
            let authors_disp = if c.from_authors.is_empty() {
                "unknown".to_string()
            } else {
                escape_terminal_text(&c.from_authors.join(", ")).into_owned()
            };
            println!(
                "  [CONFLICT p{}] (authors: {}): into={:?} vs from={:?}",
                c.para_idx,
                authors_disp,
                escape_terminal_text(&c.into_text),
                escape_terminal_text(&c.from_text)
            );
        }
    }
    Ok(())
}

fn strip_verbatim_drive_path(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        if b.len() >= 2
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b.len() == 2 || b[2] == b'\\' || b[2] == b'/')
        {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

fn normalize_canonical_path(path: PathBuf) -> PathBuf {
    let stripped = strip_verbatim_drive_path(&path);
    if stripped != path && stripped.to_string_lossy().len() < 260 {
        stripped
    } else {
        path
    }
}

fn canonicalize_maybe_new(path: &Path) -> Result<PathBuf, String> {
    if path.exists() {
        let canon = std::fs::canonicalize(path)
            .map_err(|e| format!("cannot access '{}': {e}", path.display()))?;
        return Ok(normalize_canonical_path(canon));
    }
    let abs_like = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("cannot determine current directory: {e}"))?
            .join(path)
    };
    let mut existing = abs_like.as_path();
    let mut tail_segments: Vec<&std::ffi::OsStr> = Vec::new();
    while !existing.exists() {
        let comp = existing
            .file_name()
            .ok_or_else(|| format!("cannot resolve output path '{}'", path.display()))?;
        tail_segments.push(comp);
        existing = existing
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| format!("cannot resolve output directory for '{}'", path.display()))?;
    }
    let mut resolved = std::fs::canonicalize(existing).map_err(|e| {
        format!(
            "cannot resolve existing ancestor directory '{}': {e}",
            existing.display()
        )
    })?;
    for seg in tail_segments.into_iter().rev() {
        resolved.push(seg);
    }
    Ok(normalize_canonical_path(resolved))
}

/// Produces a clean submission-ready `.docx` at `out_path` from a tracked/reviewed
/// source `src_path`, never mutating `src_path` in place.
pub fn apply_review_export_clean(
    src_path: &Path,
    out_path: &Path,
    opts: &ExportCleanOptions,
) -> Result<ExportCleanReport, String> {
    apply_review_export_clean_with_commit(
        src_path,
        out_path,
        opts,
        CommitOptions {
            dry_run: opts.dry_run,
            word_sync: false,
            session_backup: false,
            expected_sha256: None,
            diff: false,
        },
    )
    .map(|(rep, _)| rep)
}

fn apply_review_export_clean_with_commit(
    src_path: &Path,
    out_path: &Path,
    opts: &ExportCleanOptions,
    commit: CommitOptions,
) -> Result<(ExportCleanReport, WriteHashes), String> {
    let canon_src = normalize_canonical_path(
        std::fs::canonicalize(src_path)
            .map_err(|e| format!("cannot access '{}': {e}", src_path.display()))?,
    );
    let canon_out = canonicalize_maybe_new(out_path)?;
    if strip_verbatim_drive_path(&canon_src) == strip_verbatim_drive_path(&canon_out) {
        return Err(
            "export-clean requires a separate output path: output must differ from source tracked file"
                .to_string(),
        );
    }

    if let Some(ref expected) = opts.expected_sha256 {
        let actual = sha256_file_hex(&canon_src).map_err(|e| e.to_string())?;
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(format!(
                "concurrent modification detected (CONFLICT_SHA256): expected SHA-256 '{expected}', got '{actual}'"
            ));
        }
    }

    let mut pkg = DocxPackage::open(&canon_src).map_err(|e| e.to_string())?;

    let mut parts = Vec::new();
    if pkg.has_part("word/document.xml") {
        parts.push("word/document.xml".to_string());
    }
    for fixed in ["word/footnotes.xml", "word/endnotes.xml"] {
        if pkg.has_part(fixed) {
            parts.push(fixed.to_string());
        }
    }
    let mut hf_parts: Vec<String> = pkg
        .part_names()
        .into_iter()
        .filter(|p| {
            (p.starts_with("word/header") || p.starts_with("word/footer")) && p.ends_with(".xml")
        })
        .collect();
    hf_parts.sort_by(|a, b| natural_part_sort_key(a).cmp(&natural_part_sort_key(b)));
    parts.extend(hf_parts);

    let mut report = ExportCleanReport {
        source: src_path.display().to_string(),
        output: out_path.display().to_string(),
        dry_run: opts.dry_run,
        ..Default::default()
    };

    let comment_changed_parts = if opts.strip_comments {
        let owned = read_review_parts_owned(&pkg, None)?;
        let refs: Vec<(&str, &str)> = owned
            .iter()
            .map(|(n, x)| (n.as_str(), x.as_str()))
            .collect();
        let (changed_parts, stripped) =
            strip_comments_in_parts(&refs).map_err(|e| e.to_string())?;
        let mut modified_set = std::collections::BTreeSet::new();
        for (p, updated_xml) in changed_parts {
            pkg.set_part_string(&p, &updated_xml);
            modified_set.insert(p);
        }
        let comment_parts: Vec<String> = pkg
            .part_names()
            .into_iter()
            .filter(|p| p.starts_with("word/comments") && p.ends_with(".xml"))
            .collect();
        for p in comment_parts {
            pkg.remove_part(&p);
        }
        if pkg.has_part("word/_rels/document.xml.rels") {
            let rels = pkg
                .read_part_string("word/_rels/document.xml.rels")
                .map_err(|e| e.to_string())?;
            let new_rels = strip_comment_entries_from_rels(&rels).map_err(|e| e.to_string())?;
            pkg.set_part_string("word/_rels/document.xml.rels", &new_rels);
        }
        if pkg.has_part("[Content_Types].xml") {
            let ct = pkg
                .read_part_string("[Content_Types].xml")
                .map_err(|e| e.to_string())?;
            let new_ct =
                strip_comment_entries_from_content_types(&ct).map_err(|e| e.to_string())?;
            pkg.set_part_string("[Content_Types].xml", &new_ct);
        }
        report.comments_stripped += stripped;
        modified_set
    } else {
        std::collections::BTreeSet::new()
    };

    for part in &parts {
        let original = pkg.read_part_string(part).map_err(|e| e.to_string())?;
        let mut current = original;
        let mut part_modified = comment_changed_parts.contains(part);

        let idx = DocumentIndex::parse(&current).map_err(|e| format!("{part}: {e}"))?;
        let (accepted, acc_rep) =
            accept_all_revisions(&current, &idx).map_err(|e| format!("{part}: {e}"))?;
        let acc_count = acc_rep.ins_unwrapped + acc_rep.del_removed + acc_rep.prop_changes_removed;
        if acc_count > 0 || accepted != current {
            current = accepted;
            part_modified = true;
        }
        report.revisions_accepted += acc_count;
        report.hazards.extend(acc_rep.hazards);

        if opts.strip_hidden {
            let (no_hidden, h_cnt) =
                strip_hidden_text_in_xml(&current).map_err(|e| format!("{part}: {e}"))?;
            if h_cnt > 0 || no_hidden != current {
                current = no_hidden;
                report.hidden_runs_stripped += h_cnt;
                part_modified = true;
            }
        }

        let (color_xml, cleaned_cols, rem_cols) =
            scan_and_clean_review_colors(&current, opts.normalize_review_colors)
                .map_err(|e| format!("{part}: {e}"))?;
        if cleaned_cols > 0 || color_xml != current {
            current = color_xml;
            part_modified = true;
        }
        report.review_color_runs_cleaned += cleaned_cols;
        report.remaining_review_color_runs += rem_cols;

        if part_modified {
            pkg.set_part_string(part, &current);
            report.parts_cleaned.push(part.clone());
        }
    }

    if report.remaining_review_color_runs > 0 {
        report.warnings.push(format!(
            "{} run(s) still carry reviewer-like color overrides outside hyperlinks; pass --normalize-review-colors to strip them",
            report.remaining_review_color_runs
        ));
    }

    let save_rep = commit_package(
        &mut pkg,
        &canon_src,
        out_path,
        false,
        CommitOptions {
            dry_run: opts.dry_run,
            word_sync: commit.word_sync,
            session_backup: commit.session_backup,
            expected_sha256: None,
            diff: commit.diff,
        },
    )?;
    let hashes = WriteHashes::from_commit(out_path, opts.dry_run, save_rep.as_ref());
    if let Some(sr) = save_rep {
        report.output = sr.destination.display().to_string();
    }

    Ok((report, hashes))
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_review_export_clean(
    src_path: &Path,
    out_path: &Path,
    strip_hidden: bool,
    strip_comments: bool,
    normalize_review_colors: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let opts = ExportCleanOptions {
        strip_hidden,
        strip_comments,
        normalize_review_colors,
        dry_run: commit.dry_run,
        expected_sha256: commit.expected_sha256.clone(),
    };
    let (rep, hashes) = apply_review_export_clean_with_commit(src_path, out_path, &opts, commit)?;

    if json_out {
        emit_write_json_with_hashes(&rep, &hashes)?;
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Exported clean manuscript: {} revision(s) accepted, {} comment(s) stripped, {} hidden run(s) stripped, {} review color(s) cleaned ({} remaining) -> {}",
            rep.revisions_accepted,
            rep.comments_stripped,
            rep.hidden_runs_stripped,
            rep.review_color_runs_cleaned,
            rep.remaining_review_color_runs,
            escape_terminal_text(&rep.output)
        );
        for w in &rep.warnings {
            eprintln!("[wordx WARNING] {}", escape_terminal_text(w));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordx_cite::ZoteroLiveBuilder;
    use wordx_review::LineNumberStyleSpec;

    use crate::commands::{apply_new, build_validate_report};
    use crate::format_cmds::apply_format_page_pkg;

    #[test]
    fn export_clean_preserves_source_cleans_all_parts_and_validates() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_export_clean_cli");
        let dir = _dir_guard.path();

        let tracked = dir.join("tracked.docx");
        let clean = dir.join("clean.docx");
        apply_new(
            &tracked,
            "nature",
            "a4",
            Some("Manuscript"),
            Some("Author"),
            false,
        )
        .unwrap();

        let entry = wordx_cite::BibEntry {
            key: "SMITH2024".to_string(),
            uri: "http://zotero.org/users/1/items/SMITH2024".to_string(),
            title: "Adaptive convergence".to_string(),
            first_author: "Smith".to_string(),
            year: "2024".to_string(),
            csl_json: serde_json::json!({
                "id": "SMITH2024",
                "type": "article-journal",
                "title": "Adaptive convergence",
                "author": [{ "family": "Smith", "given": "A" }],
                "issued": { "date-parts": [[2024]] }
            }),
        };
        let zfield = ZoteroLiveBuilder::build_field_xml("c1", &[entry], "1", true).unwrap();

        let mut pkg = DocxPackage::open(&tracked).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            &format!(
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
                    r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" "#,
                    r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
                    r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" "#,
                    r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
                    r#"mc:Ignorable="w14"><w:body>"#,
                    r#"<w:p w14:paraId="00000001">"#,
                    r#"<w:commentRangeStart w:id="0"/>"#,
                    r#"<w:ins w:id="1" w:author="Rev" w:date="2026-01-01T00:00:00Z"><w:r><w:t>Accepted</w:t></w:r></w:ins>"#,
                    r#"<w:del w:id="2" w:author="Rev" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>Removed</w:delText></w:r></w:del>"#,
                    r#"<w:r><w:rPr><w:vanish/></w:rPr><w:t>SecretNote</w:t></w:r>"#,
                    r#"<w:r><w:rPr><w:color w:val="FF0000"/></w:rPr><w:t>RedText</w:t></w:r>"#,
                    r#"<w:r><w:rPr><w:color w:val="0000FF"/><w:rStyle w:val="Hyperlink"/></w:rPr><w:t>https://example.org</w:t></w:r>"#,
                    r#"{zfield}"#,
                    r#"<m:oMath><m:r><m:t>x</m:t></m:r></m:oMath>"#,
                    r#"<w:commentRangeEnd w:id="0"/><w:r><w:commentReference w:id="0"/></w:r>"#,
                    r#"</w:p><w:sectPr/></w:body></w:document>"#,
                ),
                zfield = zfield
            ),
        );
        pkg.set_part_string(
            "word/comments.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:comment w:id="0" w:author="Rev" w:date="2026-01-01T00:00:00Z"><w:p><w:r><w:t>Fix</w:t></w:r></w:p></w:comment>"#,
                r#"</w:comments>"#,
            ),
        );
        pkg.set_part_string(
            "word/header1.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:p><w:ins w:id="9" w:author="Rev" w:date="2026-01-01T00:00:00Z"><w:r><w:t>Hdr</w:t></w:r></w:ins>"#,
                r#"<w:r><w:rPr><w:vanish/></w:rPr><w:t>HiddenHdr</w:t></w:r></w:p>"#,
                r#"</w:hdr>"#,
            ),
        );
        pkg.set_part_string(
            "word/settings.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:docVars><w:docVar w:name="ZOTERO_PREF_1" w:val="nature"/></w:docVars>"#,
                r#"</w:settings>"#,
            ),
        );
        commit_package(
            &mut pkg,
            &tracked,
            &tracked,
            false,
            CommitOptions::default(),
        )
        .unwrap();
        let src_sha_before = sha256_file_hex(&tracked).unwrap();

        // Guard: output == source must fail cleanly.
        let same_err =
            apply_review_export_clean(&tracked, &tracked, &ExportCleanOptions::default())
                .unwrap_err();
        assert!(same_err.contains("output must differ from source"));

        // Dry run writes nothing.
        let dry_rep = apply_review_export_clean(
            &tracked,
            &clean,
            &ExportCleanOptions {
                dry_run: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(dry_rep.dry_run);
        assert!(!clean.exists());

        // Real clean export with normalize_review_colors = true and expected_sha256.
        let rep = apply_review_export_clean(
            &tracked,
            &clean,
            &ExportCleanOptions {
                strip_hidden: true,
                strip_comments: true,
                normalize_review_colors: true,
                dry_run: false,
                expected_sha256: Some(src_sha_before.clone()),
            },
        )
        .unwrap();
        assert!(rep.revisions_accepted >= 3);
        assert!(rep.comments_stripped >= 1);
        assert_eq!(rep.hidden_runs_stripped, 2);
        assert_eq!(rep.review_color_runs_cleaned, 1);
        assert_eq!(rep.remaining_review_color_runs, 0);

        // Source file must be byte-for-byte untouched!
        assert_eq!(sha256_file_hex(&tracked).unwrap(), src_sha_before);
        assert!(!dir.join("tracked.backup_session.docx").exists());

        // Clean output verification.
        let clean_pkg = DocxPackage::open(&clean).unwrap();
        assert!(!clean_pkg.has_part("word/comments.xml"));
        let doc_out = clean_pkg.read_part_string("word/document.xml").unwrap();
        assert!(!doc_out.contains("<w:ins ") && !doc_out.contains("<w:ins>"));
        assert!(!doc_out.contains("<w:del ") && !doc_out.contains("<w:del>"));
        assert!(!doc_out.contains("SecretNote"));
        assert!(!doc_out.contains("FF0000"));
        assert!(doc_out.contains(r#"<w:rStyle w:val="Hyperlink"/>"#));
        assert!(doc_out.contains("ZOTERO_ITEM CSL_CITATION"));
        assert!(doc_out.contains("<m:oMath>"));
        assert!(doc_out.contains(r#"mc:Ignorable="w14""#));
        let hdr_out = clean_pkg.read_part_string("word/header1.xml").unwrap();
        assert!(!hdr_out.contains("HiddenHdr"));
        assert!(!hdr_out.contains("<w:ins ") && !hdr_out.contains("<w:ins>"));
        let settings_out = clean_pkg.read_part_string("word/settings.xml").unwrap();
        assert!(settings_out.contains("ZOTERO_PREF_1"));

        let val = build_validate_report(&clean).unwrap();
        assert!(val.ok, "validate failed: {:?}", val.part_errors);

        // Also smoke-test LineNumber character style sync via apply_format_page_pkg.
        let mut fmt_pkg = DocxPackage::open(&clean).unwrap();
        let ln_spec = LineNumberStyleSpec {
            font: Some("Times New Roman".to_string()),
            east_asia: None,
            size_pt: Some(9.0),
            color: Some("666666".to_string()),
        };
        let mut page_spec = wordx_review::PageLayoutSpec::default();
        page_spec.line_numbers = Some(wordx_review::LineNumberMode::Continuous);
        page_spec.line_number_style = Some(ln_spec);
        apply_format_page_pkg(&mut fmt_pkg, None, &page_spec).unwrap();
        let styles_out = fmt_pkg.read_part_string("word/styles.xml").unwrap();
        assert!(styles_out.contains(r#"w:styleId="LineNumber""#));
        assert!(styles_out.contains(r#"w:sz w:val="18""#));
        assert!(styles_out.contains(r#"w:color w:val="666666""#));
    }

    #[test]
    fn multipart_review_cmds_list_summary_accept_reject_and_strip_comments_across_notes_headers_footers()
     {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_multipart_review");
        let dir = _dir_guard.path();

        let src = dir.join("multi_rev.docx");
        apply_new(&src, "nature", "a4", Some("Draft"), Some("Reviewer"), false).unwrap();

        let mut pkg = DocxPackage::open(&src).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:pPr><w:rPr><w:del w:id="1" w:author="Alice" w:date="2026-01-01T00:00:00Z"/></w:rPr></w:pPr>"#,
                r#"<w:commentRangeStart w:id="0"/><w:commentRangeStart w:id="1"/>"#,
                r#"<w:r><w:t xml:space="preserve">First </w:t><w:commentReference w:id="0"/><w:commentReference w:id="1"/></w:r>"#,
                r#"<w:commentRangeEnd w:id="0"/><w:commentRangeEnd w:id="1"/></w:p>"#,
                r#"<w:p><w:r><w:t>Second</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.set_part_string(
            "word/footnotes.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:footnote w:id="1"><w:p><w:commentRangeStart w:id="2"/><w:ins w:id="2" w:author="Bob" w:date="2026-01-02T00:00:00Z"><w:r><w:t>Footnote rev</w:t></w:r></w:ins><w:commentRangeEnd w:id="2"/><w:r><w:commentReference w:id="2"/></w:r></w:p></w:footnote>"#,
                r#"</w:footnotes>"#,
            ),
        );
        pkg.set_part_string(
            "word/endnotes.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:endnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:endnote w:id="1"><w:p><w:del w:id="3" w:author="Bob" w:date="2026-01-02T00:00:00Z"><w:r><w:delText>Endnote del</w:delText></w:r></w:del></w:p></w:endnote>"#,
                r#"</w:endnotes>"#,
            ),
        );
        pkg.set_part_string(
            "word/header1.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:p><w:ins w:id="4" w:author="Alice" w:date="2026-01-03T00:00:00Z"><w:r><w:t>Header rev</w:t></w:r></w:ins></w:p>"#,
                r#"</w:hdr>"#,
            ),
        );
        pkg.set_part_string(
            "word/footer1.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:p><w:commentRangeStart w:id="3"/><w:del w:id="5" w:author="Bob" w:date="2026-01-03T00:00:00Z"><w:r><w:delText>Footer del</w:delText></w:r></w:del><w:commentRangeEnd w:id="3"/><w:r><w:commentReference w:id="3"/></w:r></w:p>"#,
                r#"</w:ftr>"#,
            ),
        );

        let all_listed = apply_review_list_with_part(&pkg, None).unwrap();
        assert_eq!(all_listed.len(), 5);
        let scoped_doc = apply_review_list_with_scope(
            &pkg,
            None,
            &ScopeQuery {
                paras: vec!["p0".to_string()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(scoped_doc.len(), 1);
        assert_eq!(scoped_doc[0].para_idx, Some(0));
        assert_eq!(scoped_doc[0].part.as_deref(), Some("word/document.xml"));
        let fn_only = apply_review_list_with_part(&pkg, Some("footnotes.xml")).unwrap();
        assert_eq!(fn_only.len(), 1);
        assert_eq!(fn_only[0].part.as_deref(), Some("word/footnotes.xml"));
        assert!(apply_review_list_with_part(&pkg, Some("word/missing.xml")).is_err());

        let summary = apply_review_summary_with_part(&pkg, None, None).unwrap();
        assert_eq!(summary.total_revisions, 5);
        assert_eq!(summary.parts_scanned.len(), 5);

        let mut pkg_acc = pkg.clone();
        let acc_alice = apply_review_accept_with_part(
            &mut pkg_acc,
            Vec::new(),
            Some("Alice".to_string()),
            None,
        )
        .unwrap();
        assert_eq!(acc_alice.para_breaks_merged, 1);
        assert_eq!(acc_alice.ins_unwrapped, 1);
        assert_eq!(
            acc_alice.parts_updated,
            vec!["word/document.xml", "word/header1.xml"]
        );
        let doc_after = pkg_acc.read_part_string("word/document.xml").unwrap();
        assert_eq!(
            DocumentIndex::parse(&doc_after).unwrap().paragraphs.len(),
            1
        );
        assert!(doc_after.contains("<w:sectPr/>"));

        let mut pkg_rej = pkg.clone();
        let rej_bob = apply_review_reject_with_part(
            &mut pkg_rej,
            Vec::new(),
            Some("Bob".to_string()),
            false,
            None,
        )
        .unwrap();
        assert_eq!(rej_bob.ins_removed, 1);
        assert_eq!(rej_bob.del_restored, 2);
        assert_eq!(
            rej_bob.parts_updated,
            vec![
                "word/footnotes.xml",
                "word/endnotes.xml",
                "word/footer1.xml"
            ]
        );

        let mut pkg_strip = pkg;
        let stripped = strip_comments_in_package_parts(&mut pkg_strip, None).unwrap();
        assert_eq!(stripped, 12); // doc: 6, footnotes: 3, footer1: 3
        for p in [
            "word/document.xml",
            "word/footnotes.xml",
            "word/footer1.xml",
        ] {
            let xml = pkg_strip.read_part_string(p).unwrap();
            assert!(!xml.contains("commentReference"), "{p} still has ref");
            assert!(!xml.contains("commentRange"), "{p} still has range");
        }
    }

    #[test]
    fn canonicalize_maybe_new_strips_short_verbatim_prefix() {
        let short_verb = PathBuf::from(r"\\?\D:\synthetic\clean_out.docx");
        assert_eq!(
            normalize_canonical_path(short_verb),
            PathBuf::from(r"D:\synthetic\clean_out.docx")
        );
        let long_tail = "b".repeat(260);
        let long_verb = PathBuf::from(format!(r"\\?\D:\synthetic\{long_tail}.docx"));
        assert_eq!(normalize_canonical_path(long_verb.clone()), long_verb);

        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_canon_maybe_new");
        let dir = _dir_guard.path();
        let target = dir.join("out.docx");
        let resolved = canonicalize_maybe_new(&target).unwrap();
        if resolved.to_string_lossy().len() < 260 {
            assert!(!resolved.to_string_lossy().starts_with(r"\\?\"));
        }
    }
}
