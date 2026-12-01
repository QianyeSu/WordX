use std::path::{Path, PathBuf};

use serde::Serialize;
use wordx_pkg::{DocxPackage, sha256_file_hex};
use wordx_review::{
    AcceptReport, CommentExportFormat, CommentExportOptions, CommentExportReport, DiffReport,
    ExportCleanOptions, ExportCleanReport, MergeFeedbackOptions, MergeFeedbackReport, RejectReport,
    RevisionFilter, RevisionSummaryReport, accept_all_revisions, accept_revisions, diff_documents,
    export_comments_threads, format_revision_summary_markdown, list_revisions,
    merge_coauthor_feedback, parse_comment_export_format, reject_all_revisions, reject_revisions,
    resolve_comment, scan_and_clean_review_colors, strip_comments_from_document_xml,
    strip_hidden_text_in_xml, summarize_revisions,
};
use wordx_span::DocumentIndex;

use crate::commands::{
    CommitOptions, PkgReadStore, PkgWriteStore, commit_package, strip_comments_from_package,
};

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
        let prefix = if save_rep.is_some() {
            "[OK]"
        } else {
            "[DRY-RUN]"
        };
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
        let prefix = if save_rep.is_some() {
            "[OK]"
        } else {
            "[DRY-RUN]"
        };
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
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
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
        print!("{}", rep.rendered);
        if !rep.rendered.ends_with('\n') {
            println!();
        }
    }
    Ok(())
}

pub fn apply_review_summary(
    pkg: &DocxPackage,
    author: Option<&str>,
) -> Result<RevisionSummaryReport, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    Ok(summarize_revisions(&doc_xml, &idx, author))
}

pub fn cmd_review_summary(
    path: &Path,
    author: Option<&str>,
    format_raw: Option<&str>,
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
    let rep = apply_review_summary(&pkg, author)?;
    if json_out || fmt == "json" {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        print!("{}", format_revision_summary_markdown(&rep));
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
        let base_store = PkgReadStore(&base_pkg);
        let from_store = PkgReadStore(&from_pkg);
        let mut into_store = PkgWriteStore(&mut into_pkg);
        merge_coauthor_feedback(
            &base_store,
            &mut into_store,
            &from_store,
            &MergeFeedbackOptions { comments_only },
        )
        .map_err(|e| e.to_string())?
    };

    let save_rep = commit_package(&mut into_pkg, into, output, false, commit_for_save)?;
    Ok(MergeFeedbackCliReport {
        report: rep,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    })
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
    let cli_rep = apply_review_merge_feedback(base, into, from, output, comments_only, commit)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&cli_rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if cli_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let dest = cli_rep
            .destination
            .as_deref()
            .map(|d| format!(" -> {d}"))
            .unwrap_or_default();
        println!(
            "{prefix} Merged feedback: {} paragraph(s) merged, {} conflict(s), {} comment(s) imported ({} duplicate skipped){dest}",
            cli_rep.report.merged_paragraphs,
            cli_rep.report.conflicts.len(),
            cli_rep.report.comments_imported,
            cli_rep.report.comments_skipped_duplicate
        );
        for c in &cli_rep.report.conflicts {
            println!(
                "  [CONFLICT p{}] (authors: {}): into={:?} vs from={:?}",
                c.para_idx,
                if c.from_authors.is_empty() {
                    "unknown".to_string()
                } else {
                    c.from_authors.join(", ")
                },
                c.into_text,
                c.from_text
            );
        }
    }
    Ok(())
}

fn canonicalize_maybe_new(path: &Path) -> Result<PathBuf, String> {
    if path.exists() {
        return std::fs::canonicalize(path)
            .map_err(|e| format!("cannot access '{}': {e}", path.display()));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canon_parent = std::fs::canonicalize(parent).map_err(|e| {
        format!(
            "cannot resolve output directory '{}': {e}",
            parent.display()
        )
    })?;
    let file_name = path
        .file_name()
        .ok_or_else(|| format!("invalid path '{}'", path.display()))?;
    Ok(canon_parent.join(file_name))
}

/// Produces a clean submission-ready `.docx` at `out_path` from a tracked/reviewed
/// source `src_path`, never mutating `src_path` in place.
pub fn apply_review_export_clean(
    src_path: &Path,
    out_path: &Path,
    opts: &ExportCleanOptions,
) -> Result<ExportCleanReport, String> {
    let canon_src = std::fs::canonicalize(src_path)
        .map_err(|e| format!("cannot access '{}': {e}", src_path.display()))?;
    let canon_out = canonicalize_maybe_new(out_path)?;
    if canon_src == canon_out {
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
    hf_parts.sort();
    parts.extend(hf_parts);

    let mut report = ExportCleanReport {
        source: src_path.display().to_string(),
        output: out_path.display().to_string(),
        dry_run: opts.dry_run,
        ..Default::default()
    };

    let doc_comments_stripped = if opts.strip_comments {
        let n = strip_comments_from_package(&mut pkg)?;
        report.comments_stripped += n;
        n
    } else {
        0
    };

    for part in &parts {
        let original = pkg.read_part_string(part).map_err(|e| e.to_string())?;
        let mut current = original;
        let mut part_modified = part == "word/document.xml" && doc_comments_stripped > 0;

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

        if opts.strip_comments && part != "word/document.xml" {
            let (no_comments, c_cnt) =
                strip_comments_from_document_xml(&current).map_err(|e| format!("{part}: {e}"))?;
            if c_cnt > 0 || no_comments != current {
                current = no_comments;
                report.comments_stripped += c_cnt;
                part_modified = true;
            }
        }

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
            word_sync: false,
            session_backup: false,
            expected_sha256: None,
            diff: false,
        },
    )?;
    if let Some(sr) = save_rep {
        report.output = sr.destination.display().to_string();
    }

    Ok(report)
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
        expected_sha256: commit.expected_sha256,
    };
    let rep = apply_review_export_clean(src_path, out_path, &opts)?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Exported clean manuscript: {} revision(s) accepted, {} comment(s) stripped, {} hidden run(s) stripped, {} review color(s) cleaned ({} remaining) -> {}",
            rep.revisions_accepted,
            rep.comments_stripped,
            rep.hidden_runs_stripped,
            rep.review_color_runs_cleaned,
            rep.remaining_review_color_runs,
            rep.output
        );
        for w in &rep.warnings {
            eprintln!("[wordx WARNING] {w}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use wordx_cite::ZoteroLiveBuilder;
    use wordx_review::LineNumberStyleSpec;

    use crate::commands::{apply_new, build_validate_report};
    use crate::format_cmds::apply_format_page_pkg;

    #[test]
    fn export_clean_preserves_source_cleans_all_parts_and_validates() {
        let dir =
            std::env::temp_dir().join(format!("wordx_export_clean_cli_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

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

        let _ = fs::remove_dir_all(&dir);
    }
}
