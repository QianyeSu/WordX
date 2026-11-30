use std::path::Path;

use serde::Serialize;
use wordx_cite::{
    BibEntry, BibFileBackend, CitationInsertMode, EndnoteTempBuilder, MutateCitationResult,
    PreviewCiteStyle, SyncPreviewReport, ZoteroLiveBuilder, ZoteroPlaceholderBackend,
    ZoteroSqliteBackend, build_zotero_bib_field_xml, ensure_custom_props_in_content_types,
    ensure_custom_props_in_root_rels, ensure_zotero_prefs, generate_citation_id,
    mark_zotero_has_bibliography, mutate_zotero_citation_items, sync_zotero_citation_previews,
};
use wordx_pkg::DocxPackage;
use wordx_review::{EditOptions, ParaSelector, RichMode, TrackChangeBuilder, resolve_paragraph};
use wordx_span::{
    DocumentIndex, PatchSet, RunStyle, escape_xml_text, extract_editable_clusters,
    extract_para_style_template, space_preserve_attr,
};

use crate::commands::{CommitOptions, commit_package};

#[derive(Debug, Serialize)]
pub struct CiteInjectReport {
    pub para_index: usize,
    pub citation_id: Option<String>,
    pub mode: CitationInsertMode,
    pub keys: Vec<String>,
    pub display_label: String,
    pub custom_props_updated: bool,
    pub zotero_db: String,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn parse_citation_mode(raw: &str) -> Result<CitationInsertMode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "live" => Ok(CitationInsertMode::Live),
        "placeholder" => Ok(CitationInsertMode::Placeholder),
        "endnote" | "endnote_temp" | "endnote-temp" => Ok(CitationInsertMode::EndnoteTemp),
        other => Err(format!(
            "unknown citation mode '{other}' (expected 'live', 'placeholder', or 'endnote')"
        )),
    }
}

pub fn search_citations_data(
    query: &str,
    limit: usize,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
) -> Result<(String, Vec<BibEntry>), String> {
    if let Some(bib_path) = bib_file {
        let backend = BibFileBackend::open(bib_path).map_err(|e| e.to_string())?;
        let hits = backend.search_entries(query, limit);
        return Ok((backend.path().display().to_string(), hits));
    }
    let backend =
        ZoteroSqliteBackend::discover_and_open(explicit_db, config_override).map_err(|e| e.to_string())?;
    let hits = backend
        .search_entries(query, limit)
        .map_err(|e| e.to_string())?;
    Ok((backend.db_path().display().to_string(), hits))
}

pub fn cmd_cite_db_info(
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    json_out: bool,
) -> Result<(), String> {
    let backend =
        ZoteroSqliteBackend::discover_and_open(explicit_db, config_override).map_err(|e| e.to_string())?;
    let info = backend.db_info().map_err(|e| e.to_string())?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&info).map_err(|e| e.to_string())?
        );
    } else {
        println!("Zotero DB     : {}", info.db_path.display());
        println!("Discovery     : {}", info.source);
        println!(
            "User ID       : {}",
            info.user_id.as_deref().unwrap_or("(local-only)")
        );
        if let Some(ref lk) = info.local_user_key {
            println!("Local Key     : {lk}");
        }
        if let Some(sv) = info.schema_version {
            println!("Schema Ver    : {sv}");
        }
        println!(
            "Items         : {} citable ({} total)",
            info.citable_items, info.total_items
        );
        println!("Immutable Mode: {}", info.immutable_fallback);
    }
    Ok(())
}

pub fn cmd_cite_search(
    query: &str,
    limit: usize,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    json_out: bool,
) -> Result<(), String> {
    let (source_path, hits) =
        search_citations_data(query, limit, explicit_db, config_override, bib_file)?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&hits).map_err(|e| e.to_string())?
        );
    } else {
        println!("Found {} item(s) in {}:", hits.len(), source_path);
        for entry in &hits {
            let doi = entry
                .csl_json
                .get("DOI")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let journal = entry
                .csl_json
                .get("container-title")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            println!(
                "  [{}] {} ({}) - {}{}{}",
                entry.key,
                entry.first_author,
                entry.year,
                entry.title,
                if journal.is_empty() {
                    String::new()
                } else {
                    format!(" [{journal}]")
                },
                if doi.is_empty() {
                    String::new()
                } else {
                    format!(" doi:{doi}")
                }
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn apply_cite_inject(
    pkg: &mut DocxPackage,
    para: Option<&str>,
    anchor: Option<&str>,
    after: Option<&str>,
    keys: &[String],
    label: Option<&str>,
    mode: CitationInsertMode,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    style_id: Option<&str>,
    superscript: bool,
    track: bool,
    author: &str,
) -> Result<CiteInjectReport, String> {
    if keys.is_empty() {
        return Err("must specify at least one citation key (--keys KEY1,KEY2)".to_string());
    }

    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let (source_db, entries): (String, Vec<BibEntry>) = if let Some(bib_path) = bib_file {
        let backend = BibFileBackend::open(bib_path).map_err(|e| e.to_string())?;
        let items = backend.get_by_keys(&key_refs).map_err(|e| e.to_string())?;
        (backend.path().display().to_string(), items)
    } else {
        let backend = ZoteroSqliteBackend::discover_and_open(explicit_db, config_override)
            .map_err(|e| e.to_string())?;
        let items = backend.get_by_keys(&key_refs).map_err(|e| e.to_string())?;
        (backend.db_path().display().to_string(), items)
    };

    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let index = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let selector = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
    let target_para = resolve_paragraph(&index, &selector).map_err(|e| e.to_string())?;

    let tpl = extract_para_style_template(target_para.span.slice(&doc_xml));
    let display_label = label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| default_display_label(&entries, mode));

    let citation_id = if mode == CitationInsertMode::Live {
        Some(generate_citation_id())
    } else {
        None
    };

    let raw_cite_xml = match mode {
        CitationInsertMode::Live => ZoteroLiveBuilder::build_field_xml_styled(
            citation_id.as_deref().unwrap(),
            &entries,
            &display_label,
            superscript,
            &tpl.run_style,
        )
        .map_err(|e| e.to_string())?,
        CitationInsertMode::Placeholder => ZoteroPlaceholderBackend::build_placeholder_xml_styled(
            &entries,
            &display_label,
            &tpl.run_style,
        ),
        CitationInsertMode::EndnoteTemp => {
            EndnoteTempBuilder::build_temp_xml_styled(&entries, &tpl.run_style)
                .map_err(|e| e.to_string())?
        }
    };

    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: RichMode::Markup,
        allow_citation_delete: false,
    };
    let mut tb = if track {
        Some(TrackChangeBuilder::new(
            &opts.author,
            opts.resolved_date(),
            index.revision_stats.max_id,
        ))
    } else {
        None
    };

    let mut patches = PatchSet::new();
    if let Some(after_needle) = after.filter(|s| !s.is_empty()) {
        let clusters =
            extract_editable_clusters(&doc_xml, target_para.span).map_err(|e| e.to_string())?;
        let mut matched_cluster = None;
        for c in &clusters {
            if let Some(pos) = c.combined_text.find(after_needle) {
                matched_cluster = Some((c, pos + after_needle.len()));
                break;
            }
        }
        let (cluster, split_at) = matched_cluster.ok_or_else(|| {
            format!(
                "anchor substring '{after_needle}' not found in editable text of paragraph p{}",
                target_para.index
            )
        })?;

        let mut acc = 0usize;
        let mut target_run_idx = None;
        let mut offset_in_run = 0usize;
        for (i, r) in cluster.runs.iter().enumerate() {
            let next = acc + r.text.len();
            if split_at <= next {
                target_run_idx = Some(i);
                offset_in_run = split_at - acc;
                break;
            }
            acc = next;
        }
        let r_idx = target_run_idx.ok_or_else(|| "internal run offset mismatch".to_string())?;
        let run = &cluster.runs[r_idx];
        let rpr = run.rpr_xml.as_deref().unwrap_or("");
        let (left_text, right_text) = run.text.split_at(offset_in_run);

        // Live Word Zotero fields (<w:fldChar begin..end>) must remain direct <w:p> children
        // rather than wrapped in <w:ins>, matching native Zotero Word plugin output.
        let cite_fragment = if mode == CitationInsertMode::Live {
            if let Some(ref ins) = cluster.ins_wrapper {
                format!("</w:ins>{raw_cite_xml}{}", ins.open_tag)
            } else {
                raw_cite_xml.clone()
            }
        } else if let Some(ref mut builder) = tb {
            if cluster.ins_wrapper.is_some() {
                raw_cite_xml.clone()
            } else {
                builder
                    .wrap_insertion(&raw_cite_xml)
                    .map_err(|e| e.to_string())?
            }
        } else {
            raw_cite_xml.clone()
        };

        let mut rebuilt = String::new();
        if !left_text.is_empty() {
            rebuilt.push_str(&format!(
                "<w:r>{rpr}<w:t{}>{}</w:t></w:r>",
                space_preserve_attr(left_text),
                escape_xml_text(left_text)
            ));
        }
        rebuilt.push_str(&cite_fragment);
        if !right_text.is_empty() {
            rebuilt.push_str(&format!(
                "<w:r>{rpr}<w:t{}>{}</w:t></w:r>",
                space_preserve_attr(right_text),
                escape_xml_text(right_text)
            ));
        }
        patches.replace(run.run_span, rebuilt);
    } else {
        let p_xml = target_para.span.slice(&doc_xml);
        let rel_close = p_xml
            .rfind("</w:p>")
            .ok_or_else(|| format!("paragraph p{} missing </w:p>", target_para.index))?;
        let insert_at = target_para.span.start + rel_close;
        let cite_fragment = if mode == CitationInsertMode::Live {
            raw_cite_xml
        } else if let Some(ref mut builder) = tb {
            builder
                .wrap_insertion(&raw_cite_xml)
                .map_err(|e| e.to_string())?
        } else {
            raw_cite_xml
        };
        patches.insert_at(insert_at, cite_fragment);
    }

    let updated_doc = patches.apply(&doc_xml).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated_doc);

    let mut custom_props_updated = false;
    if mode == CitationInsertMode::Live {
        let had_custom = pkg.has_part("docProps/custom.xml");
        let existing_custom = if had_custom {
            Some(
                pkg.read_part_string("docProps/custom.xml")
                    .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };
        let sess = generate_citation_id();
        let (custom_xml, changed) =
            ensure_zotero_prefs(existing_custom.as_deref(), style_id, &sess)
                .map_err(|e| e.to_string())?;
        if changed {
            pkg.set_part_string("docProps/custom.xml", &custom_xml);
            custom_props_updated = true;

            if !had_custom {
                if pkg.has_part("_rels/.rels") {
                    let rels = pkg.read_part_string("_rels/.rels").map_err(|e| e.to_string())?;
                    let (new_rels, rel_changed) =
                        ensure_custom_props_in_root_rels(&rels).map_err(|e| e.to_string())?;
                    if rel_changed {
                        pkg.set_part_string("_rels/.rels", &new_rels);
                    }
                }
                if pkg.has_part("[Content_Types].xml") {
                    let ct = pkg
                        .read_part_string("[Content_Types].xml")
                        .map_err(|e| e.to_string())?;
                    let (new_ct, ct_changed) =
                        ensure_custom_props_in_content_types(&ct).map_err(|e| e.to_string())?;
                    if ct_changed {
                        pkg.set_part_string("[Content_Types].xml", &new_ct);
                    }
                }
            }
        }
    }

    Ok(CiteInjectReport {
        para_index: target_para.index,
        citation_id,
        mode,
        keys: entries.into_iter().map(|e| e.key).collect(),
        display_label,
        custom_props_updated,
        zotero_db: source_db,
        dry_run: false,
        destination: None,
    })
}

fn default_display_label(entries: &[BibEntry], mode: CitationInsertMode) -> String {
    let joined: Vec<String> = entries
        .iter()
        .map(|e| {
            if e.year.is_empty() {
                e.first_author.clone()
            } else {
                format!("{} {}", e.first_author, e.year)
            }
        })
        .collect();
    match mode {
        CitationInsertMode::Live => format!("[{}]", joined.join("; ")),
        CitationInsertMode::Placeholder => format!("[Ref: {}]", joined.join("; ")),
        CitationInsertMode::EndnoteTemp => {
            EndnoteTempBuilder::format_label(entries).unwrap_or_else(|_| format!("{{{}}}", joined.join("; ")))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_cite_inject(
    input: &Path,
    output: Option<&Path>,
    para: Option<&str>,
    anchor: Option<&str>,
    after: Option<&str>,
    keys: &[String],
    label: Option<&str>,
    mode: CitationInsertMode,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    style_id: Option<&str>,
    superscript: bool,
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let mut rep = apply_cite_inject(
        &mut pkg,
        para,
        anchor,
        after,
        keys,
        label,
        mode,
        explicit_db,
        config_override,
        bib_file,
        style_id,
        superscript,
        track,
        author,
    )?;

    let dry_run = commit.dry_run;
    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;
    rep.dry_run = dry_run;
    rep.destination = save_rep.map(|r| r.destination.display().to_string());

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Injected {:?} citation [{}] into p{} ({})",
            rep.mode,
            rep.keys.join(", "),
            rep.para_index,
            rep.display_label
        );
        if let Some(ref dest_str) = rep.destination {
            println!("  -> Saved to {dest_str}");
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct CiteBibInitReport {
    pub para_index: usize,
    pub custom_props_updated: bool,
    pub has_bibliography: bool,
    pub dry_run: bool,
    pub destination: Option<String>,
}

fn parse_flexible_para_selector(raw: &str) -> Result<ParaSelector, String> {
    let t = raw.trim();
    let is_para_spec = t.starts_with("id:")
        || t.starts_with("bm:")
        || (t.starts_with('p') && t[1..].chars().all(|c| c.is_ascii_digit()) && t.len() > 1)
        || t.chars().all(|c| c.is_ascii_digit());
    if is_para_spec {
        ParaSelector::from_args(Some(t), None).map_err(|e| e.to_string())
    } else {
        ParaSelector::from_args(None, Some(t)).map_err(|e| e.to_string())
    }
}

pub fn apply_cite_bib_init(
    pkg: &mut DocxPackage,
    after: Option<&str>,
    style_id: Option<&str>,
) -> Result<CiteBibInitReport, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;

    let (insert_offset, para_index, ppr_xml, run_style) = if let Some(after_raw) =
        after.map(str::trim).filter(|s| !s.is_empty())
    {
        let sel = parse_flexible_para_selector(after_raw)?;
        let target = resolve_paragraph(&idx, &sel).map_err(|e| e.to_string())?;
        let tpl = extract_para_style_template(target.span.slice(&doc_xml));
        (
            target.span.end,
            target.index + 1,
            tpl.p_pr_xml,
            tpl.run_style,
        )
    } else {
        let offset = doc_xml
            .rfind("<w:sectPr")
            .or_else(|| doc_xml.rfind("</w:body>"))
            .ok_or_else(|| "missing <w:sectPr> or </w:body> in word/document.xml".to_string())?;
        let run_style = idx
            .paragraphs
            .last()
            .map(|p| extract_para_style_template(p.span.slice(&doc_xml)).run_style)
            .unwrap_or_default();
        (offset, idx.paragraphs.len(), String::new(), run_style)
    };

    let bib_field = build_zotero_bib_field_xml(&run_style);
    let bib_para = format!("<w:p>{ppr_xml}{bib_field}</w:p>");
    let mut patches = PatchSet::new();
    patches.insert_at(insert_offset, bib_para);
    let updated_doc = patches.apply(&doc_xml).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated_doc);

    let had_custom = pkg.has_part("docProps/custom.xml");
    let existing_custom = if had_custom {
        Some(
            pkg.read_part_string("docProps/custom.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let sess = generate_citation_id();
    let (custom_xml, custom_props_updated) =
        mark_zotero_has_bibliography(existing_custom.as_deref(), style_id, &sess)
            .map_err(|e| e.to_string())?;
    if custom_props_updated {
        pkg.set_part_string("docProps/custom.xml", &custom_xml);
        if !had_custom {
            if pkg.has_part("_rels/.rels") {
                let rels = pkg.read_part_string("_rels/.rels").map_err(|e| e.to_string())?;
                let (new_rels, rel_changed) =
                    ensure_custom_props_in_root_rels(&rels).map_err(|e| e.to_string())?;
                if rel_changed {
                    pkg.set_part_string("_rels/.rels", &new_rels);
                }
            }
            if pkg.has_part("[Content_Types].xml") {
                let ct = pkg
                    .read_part_string("[Content_Types].xml")
                    .map_err(|e| e.to_string())?;
                let (new_ct, ct_changed) =
                    ensure_custom_props_in_content_types(&ct).map_err(|e| e.to_string())?;
                if ct_changed {
                    pkg.set_part_string("[Content_Types].xml", &new_ct);
                }
            }
        }
    }

    Ok(CiteBibInitReport {
        para_index,
        custom_props_updated,
        has_bibliography: true,
        dry_run: false,
        destination: None,
    })
}

pub fn cmd_cite_bib_init(
    input: &Path,
    output: Option<&Path>,
    after: Option<&str>,
    style_id: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let mut rep = apply_cite_bib_init(&mut pkg, after, style_id)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    rep.dry_run = dry_run;
    rep.destination = save_rep.map(|r| r.destination.display().to_string());

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Initialized Zotero bibliography field at p{} (hasBibliography=1){}",
            rep.para_index,
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct CiteEditReport {
    pub field_index: usize,
    pub citation_id: Option<String>,
    pub item_keys: Vec<String>,
    pub display_text: String,
    pub dry_run: bool,
    pub destination: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn apply_cite_edit(
    pkg: &mut DocxPackage,
    field: &str,
    append_keys: &[String],
    remove_keys: &[String],
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
) -> Result<MutateCitationResult, String> {
    if append_keys.is_empty() && remove_keys.is_empty() {
        return Err("specify at least one of --append-keys or --remove-keys".to_string());
    }

    let append_entries: Vec<BibEntry> = if append_keys.is_empty() {
        Vec::new()
    } else {
        let key_refs: Vec<&str> = append_keys.iter().map(String::as_str).collect();
        if let Some(bib_path) = bib_file {
            let backend = BibFileBackend::open(bib_path).map_err(|e| e.to_string())?;
            backend.get_by_keys(&key_refs).map_err(|e| e.to_string())?
        } else {
            let backend = ZoteroSqliteBackend::discover_and_open(explicit_db, config_override)
                .map_err(|e| e.to_string())?;
            backend.get_by_keys(&key_refs).map_err(|e| e.to_string())?
        }
    };

    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let target_num = field.trim().parse::<usize>().ok();
    let run_style: RunStyle = idx
        .fields
        .iter()
        .find(|f| target_num == Some(f.index) || f.instr_text.contains(field))
        .and_then(|f| f.para_idx)
        .and_then(|p_idx| idx.paragraphs.get(p_idx))
        .map(|p| extract_para_style_template(p.span.slice(&doc_xml)).run_style)
        .unwrap_or_default();

    let res = mutate_zotero_citation_items(
        &doc_xml,
        field,
        &append_entries,
        remove_keys,
        &run_style,
    )
    .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &res.updated_doc_xml);
    Ok(res)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_cite_edit(
    input: &Path,
    output: Option<&Path>,
    field: &str,
    append_keys: &[String],
    remove_keys: &[String],
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_cite_edit(
        &mut pkg,
        field,
        append_keys,
        remove_keys,
        explicit_db,
        config_override,
        bib_file,
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    let rep = CiteEditReport {
        field_index: res.field_index,
        citation_id: res.citation_id,
        item_keys: res.item_keys,
        display_text: res.display_text,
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
            "{prefix} Updated Zotero field #{} (keys={:?}, display='{}'){}",
            rep.field_index,
            rep.item_keys,
            rep.display_text,
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn parse_preview_cite_style(raw: &str) -> Result<PreviewCiteStyle, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "nature" | "nature-numeric" | "nature_numeric" | "numeric" => {
            Ok(PreviewCiteStyle::NatureNumeric)
        }
        "author-year" | "author_year" | "authoryear" | "apa" => Ok(PreviewCiteStyle::AuthorYear),
        other => Err(format!(
            "unknown citation preview style '{other}' (expected nature|author-year)"
        )),
    }
}

pub fn apply_cite_sync_preview(
    pkg: &mut DocxPackage,
    style_mode: PreviewCiteStyle,
) -> Result<SyncPreviewReport, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let (updated, rep) =
        sync_zotero_citation_previews(&doc_xml, style_mode).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated);
    Ok(rep)
}

pub fn cmd_cite_sync_preview(
    input: &Path,
    output: Option<&Path>,
    style_mode_raw: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let style_mode = parse_preview_cite_style(style_mode_raw)?;
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_cite_sync_preview(&mut pkg, style_mode)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Synced {} of {} Zotero citation preview(s) ({} unique reference(s), mode={:?}){}",
            rep.fields_updated,
            rep.fields_scanned,
            rep.unique_references,
            rep.style,
            save_rep
                .as_ref()
                .map(|r| format!(" -> {}", r.destination.display()))
                .unwrap_or_default()
        );
        for c in &rep.changes {
            println!("  field #{}: '{}' -> '{}'", c.field_index, c.before, c.after);
        }
    }
    Ok(())
}
