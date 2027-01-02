use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Serialize;
use wordx_pkg::{DocxPackage, SaveReport};
use wordx_review::comments::{
    add_comment_with_range_and_extensible, delete_comment_with_extensible,
};
use wordx_review::edit::{
    ReplaceTextOptions, ReplaceTextReport, VertAlignWarning, edit_replace_text_detailed,
};
use wordx_review::{
    AppendMarkdownExtOptions, AppendMarkdownExtReport, AppendMarkdownOptions, AppendMarkdownReport,
    EditOptions, MarkdownImageLimits, MarkdownImageResolution, ParaSelector, ParsedFrontmatter,
    ResolvedMarkdownImage, ReviewError, RichMode, ScopeQuery, SplitParaOptions,
    append_markdown_to_pkg_ext_with_image_resolver, edit_delete_paragraph, edit_insert_paragraph,
    edit_split_paragraph, ensure_comments_in_content_types, ensure_comments_in_rels,
    parse_comments, table_append_row, table_set_cell, toggle_checkbox,
};
use wordx_span::{DocumentIndex, TableRowSpan, parse_table_structure};

use crate::commands::{
    CommitOptions, PaginatedResult, PkgStore, ReadFormat, ReadView, SearchHitItem, commit_package,
    resolve_part_path, search_docx_parts_with_scope, strip_comments_from_package,
};
use crate::output::{
    WriteHashes, emit_write_json, emit_write_json_with_hashes, escape_terminal_text,
};

fn count_pr_change_tags(xml: &str) -> usize {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut count = 0usize;
    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Eof) | Err(_) => break,
            Ok(quick_xml::events::Event::Start(ref e))
            | Ok(quick_xml::events::Event::Empty(ref e)) => {
                let local = e.local_name();
                if local.as_ref().ends_with("PrChange") {
                    count += 1;
                }
            }
            _ => {}
        }
    }
    count
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn cmd_search(
    path: &Path,
    pattern: &str,
    part: Option<&str>,
    use_regex: bool,
    view: ReadView,
    json_out: bool,
    limit: Option<usize>,
    offset: Option<usize>,
    max_chars: Option<usize>,
) -> Result<(), String> {
    cmd_search_with_section(
        path, pattern, part, None, use_regex, view, json_out, limit, offset, max_chars,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn cmd_search_with_section(
    path: &Path,
    pattern: &str,
    part: Option<&str>,
    section: Option<&str>,
    use_regex: bool,
    view: ReadView,
    json_out: bool,
    limit: Option<usize>,
    offset: Option<usize>,
    max_chars: Option<usize>,
) -> Result<(), String> {
    let scope = ScopeQuery {
        section: section.map(str::to_string),
        ..Default::default()
    };
    cmd_search_with_scope(
        path, pattern, part, &scope, use_regex, view, json_out, limit, offset, max_chars,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_search_with_scope(
    path: &Path,
    pattern: &str,
    part: Option<&str>,
    scope: &ScopeQuery,
    use_regex: bool,
    view: ReadView,
    json_out: bool,
    limit: Option<usize>,
    offset: Option<usize>,
    max_chars: Option<usize>,
) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let is_all_parts = part
        .map(str::trim)
        .is_some_and(|s| s.eq_ignore_ascii_case("all"));
    let all_hits =
        search_docx_parts_with_scope(&pkg, None, part, None, scope, pattern, use_regex, view)?;
    let paginated = limit.is_some() || offset.is_some() || max_chars.is_some();

    if !paginated {
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&all_hits).map_err(|e| e.to_string())?
            );
        } else if all_hits.is_empty() {
            println!(
                "No matches for '{}'.",
                crate::output::escape_terminal_text(pattern)
            );
        } else {
            println!("Found {} matching paragraph(s):", all_hits.len());
            for h in all_hits {
                let tbl = if h.in_table { " [tbl]" } else { "" };
                let part_prefix = if is_all_parts {
                    format!(
                        "{} ",
                        crate::output::escape_terminal_text(
                            h.part.as_deref().unwrap_or("word/document.xml")
                        )
                    )
                } else {
                    String::new()
                };
                println!(
                    "[{part_prefix}p{}{tbl}] {}",
                    h.para_idx,
                    crate::output::escape_terminal_text(&h.text)
                );
            }
        }
        return Ok(());
    }

    let total = all_hits.len();
    let eff_offset = offset.unwrap_or(0);
    let eff_limit = limit.unwrap_or(usize::MAX);
    let eff_max_chars = max_chars.unwrap_or(usize::MAX);

    let mut hits: Vec<SearchHitItem> = Vec::new();
    let mut chars_used = 0usize;
    let mut has_more = false;
    for h in all_hits.into_iter().skip(eff_offset) {
        if eff_limit == 0 {
            has_more = true;
            break;
        }
        let item_chars = h.text.chars().count();
        if !hits.is_empty() && (hits.len() >= eff_limit || chars_used + item_chars > eff_max_chars)
        {
            has_more = true;
            break;
        }
        chars_used += item_chars;
        hits.push(h);
    }
    if !has_more && eff_offset + hits.len() < total {
        has_more = true;
    }

    if json_out {
        let next_offset = if has_more {
            Some(eff_offset + hits.len())
        } else {
            None
        };
        let resp = PaginatedResult {
            total,
            returned: hits.len(),
            offset: eff_offset,
            limit: limit.unwrap_or(total),
            max_bytes: max_chars.unwrap_or(0),
            truncated: has_more,
            has_more,
            next_offset,
            next_range: None,
            items: hits,
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&resp).map_err(|e| e.to_string())?
        );
    } else if total == 0 {
        println!(
            "No matches for '{}'.",
            crate::output::escape_terminal_text(pattern)
        );
    } else {
        println!(
            "Found {total} matching paragraph(s) (showing {} from offset {eff_offset}):",
            hits.len()
        );
        for h in &hits {
            let tbl = if h.in_table { " [tbl]" } else { "" };
            let part_prefix = if is_all_parts {
                format!(
                    "{} ",
                    crate::output::escape_terminal_text(
                        h.part.as_deref().unwrap_or("word/document.xml")
                    )
                )
            } else {
                String::new()
            };
            println!(
                "[{part_prefix}p{}{tbl}] {}",
                h.para_idx,
                crate::output::escape_terminal_text(&h.text)
            );
        }
        if has_more {
            println!(
                "... truncated ({} of {total} shown; next --offset {})",
                hits.len(),
                eff_offset + hits.len()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn cmd_edit_replace(
    input: &Path,
    output: Option<&Path>,
    part: Option<&str>,
    para: Option<&str>,
    anchor: Option<&str>,
    old: &str,
    new: &str,
    all: bool,
    plain: bool,
    track: bool,
    word_diff: bool,
    include_sdt: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    cmd_edit_replace_with_opts(
        input,
        output,
        part,
        para,
        anchor,
        old,
        new,
        all,
        plain,
        track,
        word_diff,
        include_sdt,
        false,
        author,
        commit,
        json_out,
    )
}

pub(crate) fn format_vert_align_warning_lines(warnings: &[VertAlignWarning]) -> Vec<String> {
    warnings
        .iter()
        .map(|w| format!("[WARNING] [{}] {}", w.code, w.message))
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_edit_replace(
    input: &Path,
    output: Option<&Path>,
    part: Option<&str>,
    para: Option<&str>,
    anchor: Option<&str>,
    old: &str,
    new: &str,
    all: bool,
    plain: bool,
    track: bool,
    word_diff: bool,
    include_sdt: bool,
    preserve_vert_align: bool,
    author: &str,
    commit: CommitOptions,
) -> Result<(ReplaceTextReport, Option<SaveReport>), String> {
    let dest = output.unwrap_or(input);
    let selector = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let part_path = resolve_part_path(part);
    let doc_xml = pkg
        .read_part_string(&part_path)
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;

    let opts = ReplaceTextOptions {
        base: EditOptions {
            track_changes: track,
            author: author.to_string(),
            date_iso: None,
            mode: if plain {
                RichMode::Plain
            } else {
                RichMode::Markup
            },
            allow_citation_delete: false,
            word_diff,
            preserve_heading_props: false,
        },
        include_sdt,
        preserve_vert_align,
    };

    let (updated, rep) =
        edit_replace_text_detailed(&doc_xml, &idx, &selector, old, new, all, &opts)
            .map_err(|e| e.to_string())?;
    if part_path != "word/document.xml" {
        let updated_idx = DocumentIndex::parse(&updated).map_err(|e| e.to_string())?;
        if !updated_idx.ignorable_ok {
            return Err(format!(
                "{part_path} failed mc:Ignorable check after edit: {:?}",
                updated_idx.missing_ignorable_prefixes
            ));
        }
    }
    pkg.set_part_string(&part_path, &updated);

    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;
    Ok((rep, save_rep))
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_edit_replace_with_opts(
    input: &Path,
    output: Option<&Path>,
    part: Option<&str>,
    para: Option<&str>,
    anchor: Option<&str>,
    old: &str,
    new: &str,
    all: bool,
    plain: bool,
    track: bool,
    word_diff: bool,
    include_sdt: bool,
    preserve_vert_align: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let (rep, save_rep) = execute_edit_replace(
        input,
        output,
        part,
        para,
        anchor,
        old,
        new,
        all,
        plain,
        track,
        word_diff,
        include_sdt,
        preserve_vert_align,
        author,
        commit,
    )?;

    for line in format_vert_align_warning_lines(&rep.warnings) {
        eprintln!("{line}");
    }

    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] Replaced {} occurrence(s) in p{} (track={}) -> {}",
            rep.base.replacements,
            rep.base.para_idx,
            rep.base.track_changes,
            sr.destination.display()
        );
    } else {
        println!(
            "[DRY-RUN] Would replace {} occurrence(s) in p{} (track={}).",
            rep.base.replacements, rep.base.para_idx, rep.base.track_changes
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_edit_insert(
    input: &Path,
    output: Option<&Path>,
    para: Option<&str>,
    anchor: Option<&str>,
    before: bool,
    text: &str,
    plain: bool,
    track: bool,
    preserve_heading_props: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let selector = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;

    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: if plain {
            RichMode::Plain
        } else {
            RichMode::Markup
        },
        allow_citation_delete: false,
        word_diff: true,
        preserve_heading_props,
    };

    let (updated, rep) = edit_insert_paragraph(&doc_xml, &idx, &selector, before, text, &opts)
        .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);

    let dry_run = commit.dry_run;
    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;
    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] {} relative to p{} (track={}) -> {}",
            rep.action,
            rep.para_idx,
            rep.track_changes,
            sr.destination.display()
        );
    } else {
        println!(
            "[DRY-RUN] Would {} relative to p{} (track={}).",
            rep.action, rep.para_idx, rep.track_changes
        );
    }
    Ok(())
}

fn has_unsupported_image_uri_scheme(url: &str) -> bool {
    if url.contains("://") {
        return true;
    }
    if let Some((prefix, _)) = url.split_once(':') {
        // Allow single-letter Windows drive prefixes like `C:\...` or `C:/...`; reject URI schemes such as `data:` or `mailto:`.
        if prefix.len() > 1
            && prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return true;
        }
    }
    false
}

pub(crate) fn markdown_image_base_dir(
    md_file: Option<&Path>,
    resource_dir: Option<&Path>,
) -> PathBuf {
    if let Some(dir) = resource_dir {
        return dir.to_path_buf();
    }
    if let Some(parent) = md_file.and_then(Path::parent)
        && !parent.as_os_str().is_empty()
    {
        return parent.to_path_buf();
    }
    PathBuf::from(".")
}

fn generic_sandbox_image_error(err: &str) -> &'static str {
    if err.starts_with("access denied:") {
        "access denied: outside allowed MCP sandbox directory (read)"
    } else if err.starts_with("cannot access") {
        "file not found or inaccessible"
    } else {
        "invalid image path"
    }
}

pub(crate) fn resolve_local_markdown_image(
    url: &str,
    base_dir: &Path,
    max_image_bytes: usize,
    sandbox: Option<&crate::mcp::McpSandbox>,
) -> Result<MarkdownImageResolution, ReviewError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Ok(MarkdownImageResolution::Skipped {
            reason: "skipped image with empty URL".to_string(),
        });
    }
    let display_ref = if sandbox.is_some() {
        wordx_cite::redact_home_path(trimmed)
    } else {
        trimmed.to_string()
    };
    if has_unsupported_image_uri_scheme(trimmed) {
        return Ok(MarkdownImageResolution::Skipped {
            reason: format!("skipped image '{display_ref}': unsupported URI scheme"),
        });
    }

    let raw_candidate = base_dir.join(trimmed);
    let resolved_path = if let Some(sb) = sandbox {
        match sb.check_read_path(&raw_candidate) {
            Ok(canon) => canon,
            Err(first_err) => {
                if trimmed.contains("%20") {
                    let alt_candidate = base_dir.join(trimmed.replace("%20", " "));
                    match sb.check_read_path(&alt_candidate) {
                        Ok(canon) => canon,
                        Err(_) => {
                            return Ok(MarkdownImageResolution::Skipped {
                                reason: format!(
                                    "image '{display_ref}': {}",
                                    generic_sandbox_image_error(&first_err)
                                ),
                            });
                        }
                    }
                } else {
                    return Ok(MarkdownImageResolution::Skipped {
                        reason: format!(
                            "image '{display_ref}': {}",
                            generic_sandbox_image_error(&first_err)
                        ),
                    });
                }
            }
        }
    } else if raw_candidate.is_file() {
        raw_candidate
    } else if trimmed.contains("%20") {
        let alt_candidate = base_dir.join(trimmed.replace("%20", " "));
        if alt_candidate.is_file() {
            alt_candidate
        } else {
            raw_candidate
        }
    } else {
        raw_candidate
    };

    let meta = match fs::metadata(&resolved_path) {
        Ok(m) => m,
        Err(e) => {
            let reason = if sandbox.is_some() {
                format!("image '{display_ref}': cannot access image: {e}")
            } else {
                format!(
                    "image '{trimmed}': cannot access '{}': {e}",
                    resolved_path.display()
                )
            };
            return Ok(MarkdownImageResolution::Skipped { reason });
        }
    };
    if !meta.is_file() {
        let reason = if sandbox.is_some() {
            format!("image '{display_ref}': path is not a regular file")
        } else {
            format!(
                "image '{trimmed}': '{}' is not a regular file",
                resolved_path.display()
            )
        };
        return Ok(MarkdownImageResolution::Skipped { reason });
    }
    if meta.len() > max_image_bytes as u64 {
        return Ok(MarkdownImageResolution::Skipped {
            reason: format!(
                "image '{display_ref}': size {} bytes exceeds per-image cap of {max_image_bytes} bytes",
                meta.len()
            ),
        });
    }

    let file = match fs::File::open(&resolved_path) {
        Ok(f) => f,
        Err(e) => {
            let reason = if sandbox.is_some() {
                format!("image '{display_ref}': cannot open image: {e}")
            } else {
                format!(
                    "image '{trimmed}': cannot open '{}': {e}",
                    resolved_path.display()
                )
            };
            return Ok(MarkdownImageResolution::Skipped { reason });
        }
    };
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(max_image_bytes));
    if let Err(e) = file
        .take((max_image_bytes as u64).saturating_add(1))
        .read_to_end(&mut bytes)
    {
        let reason = if sandbox.is_some() {
            format!("image '{display_ref}': failed reading image: {e}")
        } else {
            format!(
                "image '{trimmed}': failed reading '{}': {e}",
                resolved_path.display()
            )
        };
        return Ok(MarkdownImageResolution::Skipped { reason });
    }
    if bytes.len() > max_image_bytes {
        return Ok(MarkdownImageResolution::Skipped {
            reason: format!(
                "image '{display_ref}': size exceeds per-image cap of {max_image_bytes} bytes"
            ),
        });
    }

    let name = resolved_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_string);
    Ok(MarkdownImageResolution::Resolved(ResolvedMarkdownImage {
        bytes,
        name,
    }))
}

#[derive(Debug, Serialize)]
pub struct AppendMdReportJson {
    #[serde(flatten)]
    pub base: AppendMarkdownReport,
    pub footnotes_inserted: usize,
    pub callouts_inserted: usize,
    pub task_items_inserted: usize,
    pub images_embedded: usize,
    pub images_skipped: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub image_warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frontmatter: Option<ParsedFrontmatter>,
}

impl From<AppendMarkdownExtReport> for AppendMdReportJson {
    fn from(r: AppendMarkdownExtReport) -> Self {
        Self {
            base: r.base,
            footnotes_inserted: r.footnotes_inserted,
            callouts_inserted: r.callouts_inserted,
            task_items_inserted: r.task_items_inserted,
            images_embedded: r.images_embedded,
            images_skipped: r.images_skipped,
            image_warnings: r.image_warnings,
            frontmatter: r.frontmatter,
        }
    }
}

#[cfg(test)]
pub fn apply_edit_append_md(
    pkg: &mut DocxPackage,
    md_str: Option<&str>,
    md_file: Option<&Path>,
    after: Option<&str>,
    track: bool,
    author: &str,
) -> Result<AppendMarkdownReport, String> {
    apply_edit_append_md_ext_with_opts(pkg, md_str, md_file, None, after, track, author, None)
        .map(|r| r.base)
}

#[cfg(test)]
pub fn apply_edit_append_md_ext(
    pkg: &mut DocxPackage,
    md_str: Option<&str>,
    md_file: Option<&Path>,
    after: Option<&str>,
    track: bool,
    author: &str,
) -> Result<AppendMarkdownExtReport, String> {
    apply_edit_append_md_ext_with_opts(pkg, md_str, md_file, None, after, track, author, None)
}

#[allow(clippy::too_many_arguments)]
pub fn apply_edit_append_md_ext_with_opts(
    pkg: &mut DocxPackage,
    md_str: Option<&str>,
    md_file: Option<&Path>,
    resource_dir: Option<&Path>,
    after: Option<&str>,
    track: bool,
    author: &str,
    sandbox: Option<&crate::mcp::McpSandbox>,
) -> Result<AppendMarkdownExtReport, String> {
    let md_content = match (md_str, md_file) {
        (Some(s), None) => s.to_string(),
        (None, Some(p)) => {
            let bytes = fs::read(p).map_err(|e| e.to_string())?;
            wordx_pkg::decode_xml_bytes_to_string(&p.display().to_string(), bytes)
                .map_err(|e| e.to_string())?
        }
        _ => {
            return Err("specify exactly one of --md or --md-file".to_string());
        }
    };
    let base_dir = markdown_image_base_dir(md_file, resource_dir);
    let limits = MarkdownImageLimits::default();
    let mut store = PkgStore(pkg);
    append_markdown_to_pkg_ext_with_image_resolver(
        &mut store,
        &md_content,
        &AppendMarkdownExtOptions {
            base: AppendMarkdownOptions {
                after: after.map(str::to_string),
                track_changes: track,
                author: author.to_string(),
                date_iso: None,
            },
            no_trailing_empty_para: false,
            apply_frontmatter_to_core: true,
        },
        limits,
        |url| resolve_local_markdown_image(url, &base_dir, limits.max_image_bytes, sandbox),
    )
    .map_err(|e| e.to_string())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_edit_append_md(
    input: &Path,
    output: Option<&Path>,
    md: Option<&str>,
    md_file: Option<&Path>,
    resource_dir: Option<&Path>,
    after: Option<&str>,
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_edit_append_md_ext_with_opts(
        &mut pkg,
        md,
        md_file,
        resource_dir,
        after,
        track,
        author,
        None,
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;

    #[derive(Serialize)]
    struct AppendMdCliOut {
        #[serde(flatten)]
        report: AppendMdReportJson,
        dry_run: bool,
        destination: Option<String>,
    }
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let out = AppendMdCliOut {
        report: rep.into(),
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&out, &hashes)?;
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let tail = out
            .destination
            .as_deref()
            .map(|d| format!(" -> {d}"))
            .unwrap_or_default();
        let img_part = if out.report.images_embedded > 0 || out.report.images_skipped > 0 {
            format!(
                ", images_embedded={}, images_skipped={}",
                out.report.images_embedded, out.report.images_skipped
            )
        } else {
            String::new()
        };
        println!(
            "{prefix} Appended Markdown (paras={}, headings={}, lists={}, tables={}, math={}, footnotes={}, callouts={}, tasks={}{img_part}, track={}){tail}",
            out.report.base.paragraphs_inserted,
            out.report.base.headings_inserted,
            out.report.base.lists_inserted,
            out.report.base.tables_inserted,
            out.report.base.math_blocks_inserted,
            out.report.footnotes_inserted,
            out.report.callouts_inserted,
            out.report.task_items_inserted,
            out.report.base.track_changes
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_edit_delete(
    input: &Path,
    output: Option<&Path>,
    para: Option<&str>,
    anchor: Option<&str>,
    track: bool,
    author: &str,
    allow_citation_delete: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let selector = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;

    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: RichMode::Plain,
        allow_citation_delete,
        word_diff: true,
        preserve_heading_props: false,
    };

    let (updated, rep) =
        edit_delete_paragraph(&doc_xml, &idx, &selector, &opts).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);

    let dry_run = commit.dry_run;
    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;
    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] Deleted p{} (track={}) -> {}",
            rep.para_idx,
            rep.track_changes,
            sr.destination.display()
        );
    } else {
        println!(
            "[DRY-RUN] Would delete p{} (track={}).",
            rep.para_idx, rep.track_changes
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_edit_split_para(
    input: &Path,
    output: Option<&Path>,
    part: Option<&str>,
    para: Option<&str>,
    anchor: Option<&str>,
    split_anchor: Option<&str>,
    occurrence: Option<usize>,
    before: bool,
    char_offset: Option<usize>,
    track: bool,
    author: &str,
    preserve_heading_props: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let selector = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let part_path = resolve_part_path(part);
    let doc_xml = pkg
        .read_part_string(&part_path)
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;

    let opts = SplitParaOptions {
        anchor: split_anchor.map(str::to_string),
        occurrence,
        before,
        char_offset,
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        preserve_heading_props,
    };

    let (updated, rep) =
        edit_split_paragraph(&doc_xml, &idx, &selector, &opts).map_err(|e| e.to_string())?;
    if part_path != "word/document.xml" {
        let updated_idx = DocumentIndex::parse(&updated).map_err(|e| e.to_string())?;
        if !updated_idx.ignorable_ok {
            return Err(format!(
                "{part_path} failed mc:Ignorable check after edit: {:?}",
                updated_idx.missing_ignorable_prefixes
            ));
        }
    }
    pkg.set_part_string(&part_path, &updated);

    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;
    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] Split p{} -> p{}, p{} (track={}) -> {}",
            rep.para_idx,
            rep.para_idx,
            rep.new_para_idx,
            rep.track_changes,
            sr.destination.display()
        );
    } else {
        println!(
            "[DRY-RUN] Would split p{} -> p{}, p{} (track={}).",
            rep.para_idx, rep.para_idx, rep.new_para_idx, rep.track_changes
        );
    }
    Ok(())
}

pub fn cmd_table_list(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&idx.tables).map_err(|e| e.to_string())?
        );
    } else if idx.tables.is_empty() {
        println!("No tables found.");
    } else {
        println!("Found {} table(s):", idx.tables.len());
        for t in &idx.tables {
            if t.nesting_depth > 0 {
                println!(
                    "  table {}: {} row(s) x {} col(s) (nested depth={}, parent=table {})",
                    t.index,
                    t.rows,
                    t.cols,
                    t.nesting_depth,
                    t.parent_table_idx
                        .map_or_else(|| "?".to_string(), |p| p.to_string())
                );
            } else {
                println!("  table {}: {} row(s) x {} col(s)", t.index, t.rows, t.cols);
            }
        }
    }
    Ok(())
}

pub fn format_table_read_markdown(rows: &[TableRowSpan]) -> Vec<String> {
    rows.iter()
        .map(|r| {
            let cells: Vec<String> = r
                .cells
                .iter()
                .map(|c| {
                    let coord = if c.grid_span > 1 {
                        format!(
                            "[r{}c{}..c{} span={}]",
                            r.row_idx,
                            c.grid_col,
                            c.grid_col + c.grid_span - 1,
                            c.grid_span
                        )
                    } else {
                        format!("[r{}c{}]", r.row_idx, c.grid_col)
                    };
                    let vmerge_tag = match c.v_merge {
                        Some(ref vm) => format!(" [vMerge={vm}]"),
                        None => String::new(),
                    };
                    let nested_tag = if c.has_nested_table {
                        " [nested table]"
                    } else {
                        ""
                    };
                    format!(
                        "{coord} {}{vmerge_tag}{nested_tag}",
                        c.text.replace('\n', " / ")
                    )
                })
                .collect();
            format!("| {} |", cells.join(" | "))
        })
        .collect()
}

pub fn cmd_table_read(path: &Path, table_idx: usize, format: ReadFormat) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let tbl = idx.tables.get(table_idx).ok_or_else(|| {
        format!(
            "table index {table_idx} out of range (0..{})",
            idx.tables.len()
        )
    })?;
    let rows = parse_table_structure(&doc_xml, tbl.span).map_err(|e| e.to_string())?;

    match format {
        ReadFormat::Json => {
            println!(
                "{}",
                serde_json::to_string_pretty(&rows).map_err(|e| e.to_string())?
            );
        }
        ReadFormat::Md => {
            for line in format_table_read_markdown(&rows) {
                println!("{}", escape_terminal_text(&line));
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_table_set_cell(
    input: &Path,
    output: Option<&Path>,
    table_idx: usize,
    row_idx: usize,
    col_idx: usize,
    text: &str,
    markup: bool,
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: if markup {
            RichMode::Markup
        } else {
            RichMode::Plain
        },
        allow_citation_delete: false,
        word_diff: true,
        preserve_heading_props: false,
    };

    let (updated, rep) = table_set_cell(&doc_xml, &idx, table_idx, row_idx, col_idx, text, &opts)
        .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);

    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;
    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] Updated table {table_idx} cell ({row_idx}, {col_idx}) -> {}",
            sr.destination.display()
        );
    } else {
        println!("[DRY-RUN] Would update table {table_idx} cell ({row_idx}, {col_idx}).");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_table_append_row(
    input: &Path,
    output: Option<&Path>,
    table_idx: usize,
    cells_raw: &str,
    delimiter: &str,
    markup: bool,
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    if delimiter.is_empty() {
        return Err("table cell delimiter must not be empty".to_string());
    }
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let cells: Vec<String> = cells_raw.split(delimiter).map(|s| s.to_string()).collect();
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: if markup {
            RichMode::Markup
        } else {
            RichMode::Plain
        },
        allow_citation_delete: false,
        word_diff: true,
        preserve_heading_props: false,
    };

    let (updated, rep) =
        table_append_row(&doc_xml, &idx, table_idx, &cells, &opts).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);

    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;
    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] Appended row ({} cells) to table {table_idx} -> {}",
            cells.len(),
            sr.destination.display()
        );
    } else {
        println!(
            "[DRY-RUN] Would append row ({} cells) to table {table_idx}.",
            cells.len()
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_table_checkbox(
    input: &Path,
    output: Option<&Path>,
    label: &str,
    checked: bool,
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: RichMode::Plain,
        allow_citation_delete: false,
        word_diff: true,
        preserve_heading_props: false,
    };

    let (updated, rep) =
        toggle_checkbox(&doc_xml, &idx, label, checked, &opts).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);

    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;
    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] Set checkbox '{label}' checked={checked} in p{} ({} change) -> {}",
            rep.para_idx,
            rep.replacements,
            sr.destination.display()
        );
    } else {
        println!(
            "[DRY-RUN] Would set checkbox '{label}' checked={checked} in p{}.",
            rep.para_idx
        );
    }
    Ok(())
}

pub fn cmd_review_stats(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let review_parts = crate::review_cmds::collect_review_part_names(&pkg, None)?;
    let refs: Vec<&str> = review_parts.iter().map(String::as_str).collect();
    let batch = pkg
        .read_parts_batch_strings(&refs)
        .map_err(|e| e.to_string())?;

    let mut ins_count = 0usize;
    let mut del_count = 0usize;
    let mut moves_from = 0usize;
    let mut moves_to = 0usize;
    let mut prop_changes = 0usize;
    let mut max_id = 0u64;
    let mut authors = std::collections::BTreeSet::new();
    for part_name in &review_parts {
        let xml = batch
            .get(part_name)
            .ok_or_else(|| format!("missing OOXML part: {part_name}"))?;
        let idx = DocumentIndex::parse(xml).map_err(|e| e.to_string())?;
        ins_count += idx.revision_stats.ins_count;
        del_count += idx.revision_stats.del_count;
        moves_from += idx.revision_stats.move_from_count;
        moves_to += idx.revision_stats.move_to_count;
        prop_changes += idx.revision_stats.tbl_grid_change_count + count_pr_change_tags(xml);
        max_id = max_id.max(idx.revision_stats.max_id);
        for a in idx.revision_stats.authors {
            authors.insert(a);
        }
    }

    let comments_count = if pkg.has_part("word/comments.xml") {
        let cxml = pkg
            .read_part_string("word/comments.xml")
            .map_err(|e| e.to_string())?;
        parse_comments(&cxml).map(|c| c.len()).unwrap_or(0)
    } else {
        0
    };

    #[derive(Serialize)]
    struct ReviewStatsOut {
        ins_count: usize,
        del_count: usize,
        moves_from: usize,
        moves_to: usize,
        prop_changes: usize,
        max_id: u64,
        authors: Vec<String>,
        comments_count: usize,
        parts_scanned: Vec<String>,
    }

    let out = ReviewStatsOut {
        ins_count,
        del_count,
        moves_from,
        moves_to,
        prop_changes,
        max_id,
        authors: authors.into_iter().collect(),
        comments_count,
        parts_scanned: review_parts,
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
    } else {
        let safe_authors: Vec<String> = out
            .authors
            .iter()
            .map(|a| escape_terminal_text(a).into_owned())
            .collect();
        println!(
            "Track Changes: {} <w:ins>, {} <w:del>, {} <w:moveFrom>, {} <w:moveTo>, {} prop_changes (max_id={}) across {} part(s) | Authors: {:?} | Comments: {}",
            out.ins_count,
            out.del_count,
            out.moves_from,
            out.moves_to,
            out.prop_changes,
            out.max_id,
            out.parts_scanned.len(),
            safe_authors,
            out.comments_count
        );
    }
    Ok(())
}

pub fn cmd_review_accept_all(
    input: &Path,
    output: Option<&Path>,
    strip_comments: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    cmd_review_accept_all_with_part(input, output, strip_comments, None, commit, json_out)
}

pub fn cmd_review_accept_all_with_part(
    input: &Path,
    output: Option<&Path>,
    strip_comments: bool,
    part: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep =
        crate::review_cmds::apply_review_accept_all_with_part(&mut pkg, strip_comments, part)?;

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
            "{prefix} Accepted {} <w:ins>, removed {} <w:del>, {} prop changes, {} comment markers{parts_note}; hazards={}",
            rep.ins_unwrapped,
            rep.del_removed,
            rep.prop_changes_removed,
            rep.comments_stripped,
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

#[derive(Debug, Serialize)]
pub struct CommentStripCliReport {
    pub stripped_markers: usize,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn cmd_comments_strip(
    input: &Path,
    output: Option<&Path>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let stripped = strip_comments_from_package(&mut pkg)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    if json_out {
        let out_rep = CommentStripCliReport {
            stripped_markers: stripped,
            dry_run: save_rep.is_none(),
            destination: save_rep
                .as_ref()
                .map(|sr| sr.destination.display().to_string()),
        };
        emit_write_json(&out_rep, dest, dry_run, save_rep.as_ref())?;
    } else if let Some(sr) = save_rep {
        println!(
            "[OK] Stripped {stripped} comment marker(s) and cleaned comment parts -> {}",
            sr.destination.display()
        );
    } else {
        println!("[DRY-RUN] Would strip {stripped} comment marker(s).");
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct CommentAddCliReport {
    pub comment_id: u64,
    pub para_idx: usize,
    pub para_id_hex: String,
    pub anchored_text: String,
    pub dry_run: bool,
    pub destination: Option<String>,
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn apply_comments_add(
    pkg: &mut DocxPackage,
    para: Option<&str>,
    anchor: Option<&str>,
    target_text: Option<&str>,
    text: &str,
    author: &str,
    initials: Option<&str>,
    reply_to: Option<&str>,
) -> Result<wordx_review::AddCommentResult, String> {
    apply_comments_add_with_range(
        pkg,
        para,
        None,
        anchor,
        target_text,
        text,
        author,
        initials,
        reply_to,
    )
}

fn read_optional_part(pkg: &DocxPackage, part: &str) -> Result<Option<String>, String> {
    if pkg.has_part(part) {
        pkg.read_part_string(part)
            .map(Some)
            .map_err(|e| e.to_string())
    } else {
        Ok(None)
    }
}

fn write_comment_sidecars(
    pkg: &mut DocxPackage,
    doc_xml: &str,
    comments_xml: &str,
    ext_xml: Option<&str>,
    ids_xml: Option<&str>,
    extensible_xml: Option<&str>,
) {
    pkg.set_part_string("word/document.xml", doc_xml);
    pkg.set_part_string("word/comments.xml", comments_xml);
    if let Some(xml) = ext_xml {
        pkg.set_part_string("word/commentsExtended.xml", xml);
    }
    if let Some(xml) = ids_xml {
        pkg.set_part_string("word/commentsIds.xml", xml);
    }
    if let Some(xml) = extensible_xml {
        pkg.set_part_string("word/commentsExtensible.xml", xml);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn apply_comments_add_with_range(
    pkg: &mut DocxPackage,
    para: Option<&str>,
    end_para: Option<&str>,
    anchor: Option<&str>,
    target_text: Option<&str>,
    text: &str,
    author: &str,
    initials: Option<&str>,
    reply_to: Option<&str>,
) -> Result<wordx_review::AddCommentResult, String> {
    let selector = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
    let end_selector = end_para
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            let is_para_token = s.starts_with("id:")
                || s.starts_with("bm:")
                || (s.starts_with('p')
                    && s.len() > 1
                    && s[1..].chars().all(|c| c.is_ascii_digit()))
                || s.chars().all(|c| c.is_ascii_digit());
            if is_para_token {
                ParaSelector::from_args(Some(s), None).map_err(|e| e.to_string())
            } else {
                ParaSelector::from_args(None, Some(s)).map_err(|e| e.to_string())
            }
        })
        .transpose()?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let existing_comments = read_optional_part(pkg, "word/comments.xml")?;
    let existing_ext = read_optional_part(pkg, "word/commentsExtended.xml")?;
    let existing_ids = read_optional_part(pkg, "word/commentsIds.xml")?;
    let existing_extensible = read_optional_part(pkg, "word/commentsExtensible.xml")?;

    let (res, updated_extensible) = add_comment_with_range_and_extensible(
        &doc_xml,
        existing_comments.as_deref(),
        existing_ext.as_deref(),
        existing_ids.as_deref(),
        existing_extensible.as_deref(),
        &selector,
        end_selector.as_ref(),
        target_text,
        text,
        author,
        initials,
        reply_to,
        None,
    )
    .map_err(|e| e.to_string())?;

    write_comment_sidecars(
        pkg,
        &res.updated_doc_xml,
        &res.updated_comments_xml,
        res.updated_comments_ext_xml.as_deref(),
        res.updated_comments_ids_xml.as_deref(),
        updated_extensible.as_deref(),
    );

    if pkg.has_part("[Content_Types].xml") {
        let ct = pkg
            .read_part_string("[Content_Types].xml")
            .map_err(|e| e.to_string())?;
        let (ct2, changed) = ensure_comments_in_content_types(&ct).map_err(|e| e.to_string())?;
        if changed {
            pkg.set_part_string("[Content_Types].xml", &ct2);
        }
    }
    if pkg.has_part("word/_rels/document.xml.rels") {
        let rels = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .map_err(|e| e.to_string())?;
        let (rels2, changed) = ensure_comments_in_rels(&rels).map_err(|e| e.to_string())?;
        if changed {
            pkg.set_part_string("word/_rels/document.xml.rels", &rels2);
        }
    }

    Ok(res)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_comments_add(
    input: &Path,
    output: Option<&Path>,
    para: Option<&str>,
    end_para: Option<&str>,
    anchor: Option<&str>,
    target_text: Option<&str>,
    text: &str,
    author: &str,
    initials: Option<&str>,
    reply_to: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_comments_add_with_range(
        &mut pkg,
        para,
        end_para,
        anchor,
        target_text,
        text,
        author,
        initials,
        reply_to,
    )?;

    let dry_run = commit.dry_run;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let out_rep = CommentAddCliReport {
        comment_id: res.comment_id,
        para_idx: res.para_idx,
        para_id_hex: res.para_id_hex.clone(),
        anchored_text: res.anchored_text.clone(),
        dry_run: save_rep.is_none(),
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };

    if json_out {
        emit_write_json_with_hashes(&out_rep, &hashes)?;
    } else {
        let prefix = if out_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Added comment #{} on p{} (paraId={}, anchor=\"{}\"){}",
            out_rep.comment_id,
            out_rep.para_idx,
            out_rep.para_id_hex,
            out_rep.anchored_text,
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
pub struct CommentDeleteCliReport {
    pub deleted_ids: Vec<String>,
    pub reparented_ids: Vec<String>,
    pub removed_doc_markers: usize,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn apply_comments_delete(
    pkg: &mut DocxPackage,
    comment_id: &str,
    cascade: bool,
) -> Result<wordx_review::DeleteCommentResult, String> {
    if !pkg.has_part("word/comments.xml") {
        return Err("document has no word/comments.xml".to_string());
    }
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let comments_xml = pkg
        .read_part_string("word/comments.xml")
        .map_err(|e| e.to_string())?;
    let comments_ext_xml = read_optional_part(pkg, "word/commentsExtended.xml")?;
    let comments_ids_xml = read_optional_part(pkg, "word/commentsIds.xml")?;
    let comments_extensible_xml = read_optional_part(pkg, "word/commentsExtensible.xml")?;

    let (res, updated_extensible) = delete_comment_with_extensible(
        &doc_xml,
        &comments_xml,
        comments_ext_xml.as_deref(),
        comments_ids_xml.as_deref(),
        comments_extensible_xml.as_deref(),
        comment_id,
        cascade,
    )
    .map_err(|e| e.to_string())?;

    write_comment_sidecars(
        pkg,
        &res.updated_doc_xml,
        &res.updated_comments_xml,
        res.updated_comments_ext_xml.as_deref(),
        res.updated_comments_ids_xml.as_deref(),
        updated_extensible.as_deref(),
    );

    Ok(res)
}

pub fn cmd_comments_delete(
    input: &Path,
    output: Option<&Path>,
    comment_id: &str,
    cascade: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_comments_delete(&mut pkg, comment_id, cascade)?;
    let dry_run = commit.dry_run;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let out_rep = CommentDeleteCliReport {
        deleted_ids: res.deleted_ids,
        reparented_ids: res.reparented_ids,
        removed_doc_markers: res.removed_doc_markers,
        dry_run: save_rep.is_none(),
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };

    if json_out {
        emit_write_json_with_hashes(&out_rep, &hashes)?;
    } else {
        let prefix = if out_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Deleted comment(s) {:?} (reparented={:?}, doc_markers_removed={}){}",
            out_rep.deleted_ids,
            out_rep.reparented_ids,
            out_rep.removed_doc_markers,
            out_rep
                .destination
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
    use crate::commands::apply_new;
    use crate::config::TempDirGuard;

    struct TestDirGuard(TempDirGuard);

    impl TestDirGuard {
        fn new(label: &str) -> Self {
            Self(TempDirGuard::create_unique(&format!("wordx_{label}")))
        }
    }

    impl std::ops::Deref for TestDirGuard {
        type Target = std::path::Path;

        fn deref(&self) -> &Self::Target {
            self.0.path()
        }
    }

    #[test]
    fn append_md_reads_utf8_bom_and_utf16le_bom_files() {
        let guard = TestDirGuard::new("edit_append_md_bom");
        let doc_path = guard.0.join("base.docx");
        apply_new(
            &doc_path,
            "nature",
            "a4",
            Some("Test"),
            Some("Author"),
            false,
        )
        .unwrap();

        let utf8_bom_md = guard.0.join("note_utf8_bom.md");
        let mut utf8_bytes = vec![0xEF, 0xBB, 0xBF];
        utf8_bytes.extend_from_slice(b"## UTF8 BOM Heading\n\nBody line one.");
        fs::write(&utf8_bom_md, utf8_bytes).unwrap();

        let utf16le_md = guard.0.join("note_utf16le.md");
        let mut utf16_bytes = vec![0xFF, 0xFE];
        for unit in "UTF16LE line two.".encode_utf16() {
            utf16_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(&utf16le_md, utf16_bytes).unwrap();

        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        let rep1 = apply_edit_append_md(&mut pkg, None, Some(&utf8_bom_md), None, false, "Author")
            .unwrap();
        assert!(rep1.paragraphs_inserted >= 2);
        let rep2 =
            apply_edit_append_md(&mut pkg, None, Some(&utf16le_md), None, false, "Author").unwrap();
        assert!(rep2.paragraphs_inserted >= 1);

        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        let idx = DocumentIndex::parse(&doc_xml).unwrap();
        let joined: String = idx
            .paragraphs
            .iter()
            .map(|p| p.final_text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("UTF8 BOM Heading"));
        assert!(joined.contains("Body line one."));
        assert!(joined.contains("UTF16LE line two."));
        assert!(!joined.contains('\u{FEFF}'));
    }

    #[test]
    fn apply_comments_add_and_delete_sync_comments_extensible_when_present() {
        let guard = TestDirGuard::new("edit_comments_extensible");
        let doc_path = guard.0.join("doc.docx");
        apply_new(
            &doc_path,
            "nature",
            "a4",
            Some("Title"),
            Some("Author"),
            false,
        )
        .unwrap();

        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        apply_edit_append_md(
            &mut pkg,
            Some("First paragraph target.\n\nSecond paragraph target."),
            None,
            None,
            false,
            "Author",
        )
        .unwrap();

        // Without word/commentsExtensible.xml, add/delete must not create it.
        let r0 = apply_comments_add(
            &mut pkg,
            None,
            Some("First paragraph"),
            Some("First paragraph"),
            "No extensible yet",
            "Reviewer",
            None,
            None,
        )
        .unwrap();
        assert!(!pkg.has_part("word/commentsExtensible.xml"));
        apply_comments_delete(&mut pkg, &r0.comment_id.to_string(), false).unwrap();
        assert!(!pkg.has_part("word/commentsExtensible.xml"));

        // When word/commentsExtensible.xml is present, add & cascade-delete keep it in sync.
        pkg.set_part_string(
            "word/commentsExtensible.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w16cex:commentsExtensible xmlns:w16cex="http://schemas.microsoft.com/office/word/2018/wordml/cex" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w16cex"/>"#,
        );

        let r1 = apply_comments_add(
            &mut pkg,
            None,
            Some("First paragraph"),
            Some("First paragraph"),
            "Parent comment",
            "Reviewer 1",
            None,
            None,
        )
        .unwrap();
        let r2 = apply_comments_add(
            &mut pkg,
            None,
            Some("First paragraph"),
            Some("First paragraph"),
            "Reply comment",
            "Author",
            None,
            Some(&r1.comment_id.to_string()),
        )
        .unwrap();
        let r3 = apply_comments_add(
            &mut pkg,
            None,
            Some("Second paragraph"),
            Some("Second paragraph"),
            "Keep this one",
            "Reviewer 2",
            None,
            None,
        )
        .unwrap();

        let cex_mid = pkg.read_part_string("word/commentsExtensible.xml").unwrap();
        assert!(cex_mid.contains(&r1.durable_id_hex));
        assert!(cex_mid.contains(&r2.durable_id_hex));
        assert!(cex_mid.contains(&r3.durable_id_hex));
        assert!(cex_mid.contains("w16cex:dateUtc="));

        apply_comments_delete(&mut pkg, &r1.comment_id.to_string(), true).unwrap();
        let cex_after = pkg.read_part_string("word/commentsExtensible.xml").unwrap();
        assert!(!cex_after.contains(&r1.durable_id_hex));
        assert!(!cex_after.contains(&r2.durable_id_hex));
        assert!(cex_after.contains(&r3.durable_id_hex));
    }

    #[test]
    fn search_part_all_scans_body_headers_footers_notes_and_comments_with_part_tags() {
        let guard = TestDirGuard::new("search_part_all");
        let doc_path = guard.join("multi.docx");
        apply_new(
            &doc_path,
            "blank",
            "a4",
            Some("Multi"),
            Some("Author"),
            false,
        )
        .unwrap();

        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>Needle in body paragraph</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        pkg.set_part_string(
            "word/header1.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:p><w:r><w:t>Needle in header one</w:t></w:r></w:p>"#,
                r#"</w:hdr>"#,
            ),
        );
        pkg.set_part_string(
            "word/footer1.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:p><w:r><w:t>Needle in footer one</w:t></w:r></w:p>"#,
                r#"</w:ftr>"#,
            ),
        );
        pkg.set_part_string(
            "word/footnotes.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:footnote w:id="1"><w:p><w:r><w:t>Needle in footnote</w:t></w:r></w:p></w:footnote>"#,
                r#"</w:footnotes>"#,
            ),
        );
        pkg.set_part_string(
            "word/endnotes.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:endnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:endnote w:id="1"><w:p><w:r><w:t>Needle in endnote</w:t></w:r></w:p></w:endnote>"#,
                r#"</w:endnotes>"#,
            ),
        );
        pkg.set_part_string(
            "word/comments.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:comment w:id="0" w:author="Rev" w:date="2026-01-01T00:00:00Z"><w:p><w:r><w:t>Needle in comment</w:t></w:r></w:p></w:comment>"#,
                r#"</w:comments>"#,
            ),
        );
        pkg.save_atomic(
            &doc_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        use crate::commands::search_docx_parts;
        let disk_pkg = DocxPackage::open(&doc_path).unwrap();
        let hits = search_docx_parts(
            &disk_pkg,
            None,
            Some("all"),
            "Needle",
            false,
            ReadView::Final,
        )
        .unwrap();
        let matched_parts: Vec<&str> = hits.iter().map(|h| h.part.as_deref().unwrap()).collect();
        assert_eq!(
            matched_parts,
            vec![
                "word/document.xml",
                "word/header1.xml",
                "word/footer1.xml",
                "word/footnotes.xml",
                "word/endnotes.xml",
                "word/comments.xml",
            ]
        );
        assert!(
            cmd_search(
                &doc_path,
                "Needle",
                Some("all"),
                false,
                ReadView::Final,
                true,
                None,
                None,
                None,
            )
            .is_ok()
        );
    }

    #[test]
    fn table_read_md_uses_logical_grid_col_matching_set_cell_on_grid_span_and_vmerge() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_table_grid_col_test");
        let dir = _dir_guard.path();
        let doc_path = dir.join("merged_table.docx");
        crate::commands::apply_new(&doc_path, "blank", "a4", None, None, true).unwrap();

        let doc_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tr>"#,
            r#"<w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>SpanAB</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>ColC</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr>"#,
            r#"<w:tr>"#,
            r#"<w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>GroupStart</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>B1</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>C1</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr>"#,
            r#"<w:tr>"#,
            r#"<w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>B2</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:r><w:t>C2</w:t></w:r></w:p></w:tc>"#,
            r#"</w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#,
        );
        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        pkg.set_part_string("word/document.xml", doc_xml);
        commit_package(
            &mut pkg,
            &doc_path,
            &doc_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        let disk_pkg = DocxPackage::open(&doc_path).unwrap();
        let disk_xml = disk_pkg.read_part_string("word/document.xml").unwrap();
        let idx = DocumentIndex::parse(&disk_xml).unwrap();
        let rows = parse_table_structure(&disk_xml, idx.tables[0].span).unwrap();
        let md_lines = format_table_read_markdown(&rows);
        assert_eq!(md_lines[0], "| [r0c0..c1 span=2] SpanAB | [r0c2] ColC |");
        assert_eq!(
            md_lines[1],
            "| [r1c0] GroupStart [vMerge=restart] | [r1c1] B1 | [r1c2] C1 |"
        );
        assert_eq!(
            md_lines[2],
            "| [r2c0]  [vMerge=continue] | [r2c1] B2 | [r2c2] C2 |"
        );

        // `table set-cell --col 2` on row 0 updates logical grid_col=2 (`[r0c2]`), not ordinal 1!
        let (updated_xml, _) = table_set_cell(
            &disk_xml,
            &idx,
            0,
            0,
            2,
            "ColC-Edited",
            &EditOptions {
                track_changes: false,
                author: "Tester".to_string(),
                date_iso: None,
                mode: RichMode::Plain,
                allow_citation_delete: false,
                word_diff: true,
                preserve_heading_props: false,
            },
        )
        .unwrap();
        let idx2 = DocumentIndex::parse(&updated_xml).unwrap();
        let rows2 = parse_table_structure(&updated_xml, idx2.tables[0].span).unwrap();
        let md2 = format_table_read_markdown(&rows2);
        assert_eq!(md2[0], "| [r0c0..c1 span=2] SpanAB | [r0c2] ColC-Edited |");
    }

    #[test]
    fn append_md_ext_supports_frontmatter_footnotes_tasks_callouts_and_table_align() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_append_md_ext_test");
        let dir = _dir_guard.path();
        let doc_path = dir.join("append_ext.docx");
        crate::commands::apply_new(&doc_path, "blank", "a4", None, None, true).unwrap();

        let md = concat!(
            "---\n",
            "title: Draft Four Study\n",
            "author: Ada Lovelace\n",
            "---\n\n",
            "# Methods\n\n",
            "Observed pattern[^n1].\n\n",
            "> [!NOTE] Calibration\n",
            "> Verified against baseline.\n\n",
            "- [x] Complete run\n",
            "- [ ] Pending check\n\n",
            "| Metric | Value | Note |\n",
            "| :--- | :---: | ---: |\n",
            "| Alpha | 0.95 | pass |\n\n",
            "[^n1]: Synthetic footnote entry.\n",
        );

        let mut pkg = DocxPackage::open(&doc_path).unwrap();
        let rep =
            apply_edit_append_md_ext(&mut pkg, Some(md), None, None, false, "Tester").unwrap();
        assert!(rep.footnotes_inserted >= 1);
        assert!(rep.callouts_inserted >= 1);
        assert!(rep.task_items_inserted >= 2);
        assert_eq!(
            rep.frontmatter.as_ref().and_then(|f| f.title.as_deref()),
            Some("Draft Four Study")
        );
        commit_package(
            &mut pkg,
            &doc_path,
            &doc_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        let reopened = DocxPackage::open(&doc_path).unwrap();
        assert!(reopened.has_part("word/footnotes.xml"));
        let core_xml = reopened.read_part_string("docProps/core.xml").unwrap();
        assert!(core_xml.contains("Draft Four Study"));
        assert!(core_xml.contains("Ada Lovelace"));
        let val = crate::commands::build_validate_report(&doc_path).unwrap();
        assert!(val.ok, "expected valid docx: {val:?}");
    }

    #[test]
    fn cmd_edit_insert_strips_heading_props_by_default_and_preserves_when_opted_in() {
        let _dir_guard =
            crate::config::TempDirGuard::create_unique("wordx_edit_heading_props_test");
        let dir = _dir_guard.path();
        let src = dir.join("heading.docx");
        let out_default = dir.join("default.docx");
        let out_preserve = dir.join("preserve.docx");
        crate::commands::apply_new(&src, "blank", "a4", Some("Heading"), Some("Tester"), false)
            .unwrap();
        let mut pkg = DocxPackage::open(&src).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:keepNext/><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>Chapter 1</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(&mut pkg, &src, &src, false, CommitOptions::default()).unwrap();

        cmd_edit_insert(
            &src,
            Some(&out_default),
            Some("p0"),
            None,
            false,
            "Body paragraph",
            true,
            false,
            false,
            "Tester",
            CommitOptions::default(),
            false,
        )
        .unwrap();
        let pkg_def = DocxPackage::open(&out_default).unwrap();
        let xml_def = pkg_def.read_part_string("word/document.xml").unwrap();
        let idx_def = DocumentIndex::parse(&xml_def).unwrap();
        let new_def = idx_def.paragraphs[1].span.slice(&xml_def);
        assert!(!new_def.contains("keepNext"), "{new_def}");
        assert!(!new_def.contains("outlineLvl"), "{new_def}");

        cmd_edit_insert(
            &src,
            Some(&out_preserve),
            Some("p0"),
            None,
            false,
            "Subheading paragraph",
            true,
            false,
            true,
            "Tester",
            CommitOptions::default(),
            false,
        )
        .unwrap();
        let pkg_pre = DocxPackage::open(&out_preserve).unwrap();
        let xml_pre = pkg_pre.read_part_string("word/document.xml").unwrap();
        let idx_pre = DocumentIndex::parse(&xml_pre).unwrap();
        let new_pre = idx_pre.paragraphs[1].span.slice(&xml_pre);
        assert!(new_pre.contains("keepNext"), "{new_pre}");
        assert!(new_pre.contains("outlineLvl"), "{new_pre}");
    }

    #[test]
    fn edit_split_para_and_scoped_search() {
        let _dir_guard =
            crate::config::TempDirGuard::create_unique("wordx_edit_split_scoped_search");
        let dir = _dir_guard.path();
        let src = dir.join("split.docx");
        apply_new(&src, "blank", "a4", Some("Split"), Some("Tester"), false).unwrap();
        let mut pkg = DocxPackage::open(&src).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Results</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Alpha beta. Gamma delta.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Before </w:t></w:r><w:fldSimple w:instr="REF _Ref1 \h"><w:r><w:t>[1]</w:t></w:r></w:fldSimple><w:r><w:t> after.</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(&mut pkg, &src, &src, false, CommitOptions::default()).unwrap();

        // --after split with track changes
        cmd_edit_split_para(
            &src,
            None,
            None,
            Some("p1"),
            None,
            Some("Alpha beta."),
            None,
            false,
            None,
            true,
            "Reviewer",
            false,
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let pkg_mid = DocxPackage::open(&src).unwrap();
        let xml_mid = pkg_mid.read_part_string("word/document.xml").unwrap();
        let idx_mid = DocumentIndex::parse(&xml_mid).unwrap();
        assert_eq!(idx_mid.paragraphs.len(), 4);
        assert_eq!(idx_mid.paragraphs[1].final_text, "Alpha beta.");
        assert_eq!(idx_mid.paragraphs[2].final_text, " Gamma delta.");
        assert!(
            idx_mid.paragraphs[1]
                .span
                .slice(&xml_mid)
                .contains("<w:ins ")
        );

        // Splitting inside protected citation field refuses cleanly
        let protected_err = cmd_edit_split_para(
            &src,
            None,
            None,
            Some("p3"),
            None,
            Some("[1]"),
            None,
            false,
            None,
            false,
            "Reviewer",
            false,
            CommitOptions::default(),
            false,
        );
        assert!(protected_err.is_err());

        // Scoped search
        let sq = ScopeQuery {
            section: Some("Results".to_string()),
            body_only: true,
            ..Default::default()
        };
        let hits = search_docx_parts_with_scope(
            &pkg_mid,
            None,
            None,
            None,
            &sq,
            "Gamma",
            false,
            ReadView::Final,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].para_idx, 2);
    }

    #[test]
    fn cli_replace_text_dry_run_warning_json_stderr_and_preserve() {
        let _dir_guard =
            crate::config::TempDirGuard::create_unique("wordx_edit_replace_vert_align_cli");
        let dir = _dir_guard.path();
        let src = dir.join("units.docx");
        let out_pres = dir.join("units_preserved.docx");
        apply_new(&src, "blank", "a4", Some("Units"), Some("Tester"), false).unwrap();
        let mut pkg = DocxPackage::open(&src).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t xml:space="preserve">Flux reaches 300 W m</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−2</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(&mut pkg, &src, &src, false, CommitOptions::default()).unwrap();

        // Dry-run without preserve_vert_align emits structured warning and stderr lines, without modifying disk.
        let dry_commit = CommitOptions {
            dry_run: true,
            ..CommitOptions::default()
        };
        let (dry_rep, dry_save) = execute_edit_replace(
            &src,
            None,
            None,
            Some("p0"),
            None,
            "Flux reaches 300 W m−2",
            "Flux exceeds 300 W m−2",
            false,
            true,
            true,
            true,
            false,
            false,
            "Reviewer",
            dry_commit,
        )
        .unwrap();
        assert!(dry_save.is_none());
        assert_eq!(dry_rep.warnings.len(), 1);
        assert_eq!(dry_rep.warnings[0].code, "VERT_ALIGN_FLATTENED");
        assert_eq!(dry_rep.warnings[0].old_vert_align_runs, 1);
        assert_eq!(dry_rep.warnings[0].new_vert_align_runs, 0);
        let stderr_lines = format_vert_align_warning_lines(&dry_rep.warnings);
        assert!(stderr_lines[0].contains("[WARNING] [VERT_ALIGN_FLATTENED]"));

        let hashes = WriteHashes::from_commit(&src, true, dry_save.as_ref());
        let json_payload = crate::output::attach_write_hashes(&dry_rep, &hashes).unwrap();
        assert_eq!(json_payload["replacements"], 1);
        assert_eq!(
            json_payload["warnings"][0]["code"].as_str(),
            Some("VERT_ALIGN_FLATTENED")
        );

        // Live call with preserve_vert_align=true preserves superscript and emits no warnings.
        cmd_edit_replace_with_opts(
            &src,
            Some(&out_pres),
            None,
            Some("p0"),
            None,
            "Flux reaches 300 W m−2",
            "Flux exceeds 300 W m−2",
            false,
            true,
            true,
            true,
            false,
            true,
            "Reviewer",
            CommitOptions::default(),
            true,
        )
        .unwrap();
        let pkg_out = DocxPackage::open(&out_pres).unwrap();
        let xml_out = pkg_out.read_part_string("word/document.xml").unwrap();
        assert!(xml_out.contains(r#"<w:vertAlign w:val="superscript"/>"#));
        assert!(!xml_out.contains("<w:delText>−2</w:delText>"));
        assert!(xml_out.contains("<w:delText>reaches</w:delText>"));
        assert!(xml_out.contains("<w:t>exceeds</w:t>"));
    }

    #[test]
    fn edit_replace_respects_session_backup_toggle() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_edit_replace_nobackup");
        let dir = _dir_guard.path();
        let src = dir.join("replace_nobackup.docx");
        crate::commands::apply_new(
            &src,
            "blank",
            "a4",
            Some("EditNoBackup"),
            Some("Tester"),
            false,
        )
        .unwrap();

        let mut pkg = DocxPackage::open(&src).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>alpha beta</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );
        commit_package(
            &mut pkg,
            &src,
            &src,
            false,
            CommitOptions {
                session_backup: false,
                ..CommitOptions::default()
            },
        )
        .unwrap();

        let backup_path = wordx_pkg::session_backup_path(&src);
        assert!(!backup_path.exists());

        cmd_edit_replace_with_opts(
            &src,
            None,
            None,
            Some("p0"),
            None,
            "alpha",
            "gamma",
            false,
            true,
            false,
            false,
            false,
            false,
            "Tester",
            CommitOptions {
                session_backup: false,
                ..CommitOptions::default()
            },
            false,
        )
        .unwrap();
        assert!(
            !backup_path.exists(),
            "session_backup=false must not create backup"
        );

        cmd_edit_replace_with_opts(
            &src,
            None,
            None,
            Some("p0"),
            None,
            "gamma",
            "delta",
            false,
            true,
            false,
            false,
            false,
            false,
            "Tester",
            CommitOptions {
                session_backup: true,
                ..CommitOptions::default()
            },
            false,
        )
        .unwrap();
        assert!(
            backup_path.is_file(),
            "session_backup=true must create backup"
        );
    }

    fn test_png_bytes() -> Vec<u8> {
        let mut b = Vec::with_capacity(33);
        b.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        b.extend_from_slice(&13u32.to_be_bytes());
        b.extend_from_slice(b"IHDR");
        b.extend_from_slice(&640u32.to_be_bytes());
        b.extend_from_slice(&320u32.to_be_bytes());
        b.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
        b
    }

    fn test_jpeg_bytes() -> Vec<u8> {
        let mut b = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08];
        b.extend_from_slice(&240u16.to_be_bytes());
        b.extend_from_slice(&480u16.to_be_bytes());
        b.extend_from_slice(&[0x03, 0x01, 0x11, 0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00]);
        b.extend_from_slice(&[0xFF, 0xD9]);
        b
    }

    fn test_svg_bytes() -> Vec<u8> {
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="320" height="160"><rect width="320" height="160"/></svg>"#
            .to_vec()
    }

    #[test]
    fn cli_new_from_md_append_md_and_batch_embed_local_images() {
        let _dir_guard = crate::config::TempDirGuard::create_unique("wordx_md_local_images");
        let dir = _dir_guard.path();
        let assets = dir.join("assets");
        fs::create_dir_all(&assets).unwrap();
        fs::write(assets.join("chart.png"), test_png_bytes()).unwrap();
        fs::write(assets.join("photo.jpg"), test_jpeg_bytes()).unwrap();
        fs::write(assets.join("diagram.svg"), test_svg_bytes()).unwrap();

        let md_path = dir.join("draft.md");
        fs::write(
            &md_path,
            concat!(
                "# Technical Report\n\n",
                "![Chart](assets/chart.png)\n\n",
                "![Photo](assets/photo.jpg)\n\n",
                "![Diagram](assets/diagram.svg)\n\n",
                "Missing ![Missing](assets/missing.png) and remote ![Ext](https://example.org/pic.png).\n",
            ),
        )
        .unwrap();

        // 1. `wordx new --from-md` embeds PNG, JPEG, and SVG relative to draft.md.
        let out_new = dir.join("report.docx");
        let new_rep = crate::commands::apply_new_from_md(
            &out_new,
            Some(&md_path),
            None,
            "blank",
            "a4",
            Some("Report"),
            Some("Author"),
            true,
        )
        .unwrap();
        let md_rep = new_rep.markdown.unwrap();
        assert_eq!(md_rep.images_embedded, 3);
        assert_eq!(md_rep.images_skipped, 1);
        assert_eq!(md_rep.image_warnings.len(), 1);

        let pkg = DocxPackage::open(&out_new).unwrap();
        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        let rels_xml = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        let ct_xml = pkg.read_part_string("[Content_Types].xml").unwrap();
        wordx_span::verify_well_formed_xml(&doc_xml).unwrap();
        assert!(pkg.has_part("word/media/image1.png"));
        assert!(pkg.has_part("word/media/image2.jpg"));
        assert!(pkg.has_part("word/media/image3.svg"));
        assert!(ct_xml.contains(r#"Extension="png""#));
        assert!(ct_xml.contains(r#"Extension="jpg""#));
        assert!(ct_xml.contains(r#"Extension="svg""#));
        assert!(rels_xml.contains(r#"Target="https://example.org/pic.png""#));
        assert!(doc_xml.contains("[Image: Missing (assets/missing.png)]"));
        let figs = wordx_review::list_figures(&doc_xml, Some(&rels_xml)).unwrap();
        assert_eq!(figs.len(), 3);
        let dupes =
            wordx_review::find_duplicate_docpr_ids(&[("word/document.xml", &doc_xml)]).unwrap();
        assert!(dupes.is_empty());

        // 2. `wordx edit append-md` with inline `--md`, `--resource-dir`, and `--track`.
        let mut pkg2 = DocxPackage::open(&out_new).unwrap();
        let app_rep = apply_edit_append_md_ext_with_opts(
            &mut pkg2,
            Some("Inline ![Badge](chart.png) inside tracked sentence."),
            None,
            Some(&assets),
            None,
            true,
            "Reviewer",
            None,
        )
        .unwrap();
        assert_eq!(app_rep.images_embedded, 1);
        assert_eq!(app_rep.images_skipped, 0);
        let doc2 = pkg2.read_part_string("word/document.xml").unwrap();
        wordx_span::verify_well_formed_xml(&doc2).unwrap();
        assert!(doc2.contains("<w:ins "));
        assert!(pkg2.has_part("word/media/image4.png"));

        // 3. Batch `append_md` with `resource_dir` embeds local image.
        let out_batch = dir.join("batch_out.docx");
        let script: crate::batch::BatchScript = serde_json::from_value(serde_json::json!({
            "ops": [
                {
                    "op": "append_md",
                    "md": "![Batch SVG](diagram.svg)",
                    "resource_dir": assets.display().to_string()
                }
            ]
        }))
        .unwrap();
        let summary = crate::batch::execute_batch_script(
            &out_new,
            Some(&out_batch),
            script,
            None,
            "Tester",
            None,
            CommitOptions {
                session_backup: false,
                ..CommitOptions::default()
            },
        )
        .unwrap();
        assert_eq!(summary.ops_executed, 1);
        let pkg_b = DocxPackage::open(&out_batch).unwrap();
        assert!(pkg_b.has_part("word/media/image4.svg"));
    }
}
