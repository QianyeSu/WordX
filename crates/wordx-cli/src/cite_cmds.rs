use std::borrow::Cow;
use std::path::Path;
use std::time::Duration;

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::Serialize;
use wordx_cite::{
    AuthorCase, BbtClient, BibEntry, BibExportFormat, BibFileBackend, CitationAuditOptions,
    CitationInsertMode, CitationItemSpec, CitationKind, CiteAuditReport, CiteImportOptions,
    CiteMergeOptions, CiteMergeReport, CiteRemoveOptions, CiteRemoveReport, CiteRepairReport,
    CompiledCslStyle, CslFetchOptions, CslRemoteSearchOptions, CslSourceOverride,
    CustomXmlCiteMetadata, DEFAULT_BBT_ENDPOINT, DEFAULT_BBT_TIMEOUT_MS, EndnoteTempBuilder,
    ExportedBibReport, MutateCitationResult, PreviewCiteStyle, RelinkPlainReport,
    RemoteStyleSearchReport, RepairOptions, ResolvedCitationItem, ResolvedJournalStyle,
    StyleFetchReport, StyleInstallReport, StyleListReport, StyleRemoveReport, StyleSearchReport,
    SyncItemDataOptions, SyncItemDataReport, SyncPreviewItem, SyncPreviewOptions,
    SyncPreviewReport, UnformatEndNoteReport, UpgradeTempReport, ZoteroImportReport,
    ZoteroLibraryInfo, ZoteroLiveBuilder, ZoteroPlaceholderBackend, ZoteroPrefs, ZoteroPrefsPatch,
    ZoteroSearchFilter, ZoteroSqliteBackend, audit_citations_in_parts_with_options,
    build_zotero_bib_field_xml, collect_cited_keys_and_dois, detect_citations_in_part,
    discover_zotero_styles_dir, ensure_custom_props_in_content_types,
    ensure_custom_props_in_root_rels, ensure_zotero_prefs, expand_tilde,
    export_embedded_citations_in_parts, fetch_csl_style, format_author_year_items,
    generate_citation_id, get_csl_style_info, import_bib_files_to_zotero_with_opts,
    inspect_custom_xml_zotero_metadata, install_csl_style, list_csl_styles,
    mark_zotero_has_bibliography, merge_zotero_citation_fields_in_parts,
    mutate_zotero_citation_items_with_opts, parse_bib_export_format, read_zotero_prefs,
    redact_home_path, relink_plain_citations_in_parts, remove_csl_style,
    remove_zotero_citation_fields, repair_citations_in_parts_with_options, resolve_journal_style,
    resolve_journal_style_slug_or_uri, resolved_item_to_citation_item, scan_word_sources_in_parts,
    search_csl_styles, search_remote_csl_styles, sync_zotero_citation_previews_in_parts_with_csl,
    sync_zotero_citation_previews_in_parts_with_options, sync_zotero_itemdata_in_parts,
    unformat_endnote_citations_in_parts, upgrade_temp_citations_in_parts, validate_citations,
    write_zotero_prefs,
};
use wordx_pkg::{DocxPackage, decode_xml_bytes_to_string};
use wordx_review::{
    EditOptions, HardenBibliographyStyleReport, ParaSelector, RichMode, TrackChangeBuilder,
    resolve_paragraph,
};
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, RunBuilder, RunStyle, escape_xml_text,
    extract_editable_clusters_with_context, extract_para_style_template,
    find_body_end_insert_offset, parse_table_structure, space_preserve_attr,
    verify_well_formed_xml,
};

use wordx_span::decode_attr_lossy;

use crate::commands::{CommitOptions, commit_package};
use crate::format_cmds::{FormatBibStyleOptions, apply_format_bib_style_full};
use crate::output::{
    WriteHashes, emit_write_json, emit_write_json_with_hashes, escape_terminal_text,
};

fn normalize_bib_csl_item_type(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "journalarticle" | "article" | "article-journal" => "article-journal".to_string(),
        "conferencepaper" | "inproceedings" | "conference" | "paper-conference" => {
            "paper-conference".to_string()
        }
        "booksection" | "incollection" | "inbook" | "chapter" => "chapter".to_string(),
        "phdthesis" | "mastersthesis" | "thesis" => "thesis".to_string(),
        "techreport" | "report" => "report".to_string(),
        other => other.to_string(),
    }
}

fn clean_cite_spec_key(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed.strip_prefix('@').unwrap_or(trimmed).trim()
}

fn strip_heading_props_from_ppr(ppr_xml: &str) -> String {
    if ppr_xml.trim().is_empty() {
        return String::new();
    }
    let mut reader = Reader::from_str(ppr_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut depth = 0usize;
    let mut remove_depth: Option<(usize, usize)> = None;
    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(ev) => ev,
            Err(_) => return ppr_xml.to_string(),
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                depth += 1;
                if depth == 2 && remove_depth.is_none() {
                    let lname = e.local_name();
                    let should_strip = match lname.as_ref() {
                        "outlineLvl" | "keepNext" | "keepLines" | "pageBreakBefore" | "numPr" => {
                            true
                        }
                        "pStyle" => e.attributes().flatten().any(|a| {
                            a.key.as_ref() == "w:val" && {
                                let v = decode_attr_lossy(&a).to_ascii_lowercase();
                                v.starts_with("heading")
                                    || v == "title"
                                    || v == "subtitle"
                                    || v.starts_with("toc")
                            }
                        }),
                        _ => false,
                    };
                    if should_strip {
                        remove_depth = Some((depth, ev_start));
                    }
                }
            }
            Event::Empty(ref e) => {
                if depth == 1 && remove_depth.is_none() {
                    let lname = e.local_name();
                    let should_strip = match lname.as_ref() {
                        "outlineLvl" | "keepNext" | "keepLines" | "pageBreakBefore" | "numPr" => {
                            true
                        }
                        "pStyle" => e.attributes().flatten().any(|a| {
                            a.key.as_ref() == "w:val" && {
                                let v = decode_attr_lossy(&a).to_ascii_lowercase();
                                v.starts_with("heading")
                                    || v == "title"
                                    || v == "subtitle"
                                    || v.starts_with("toc")
                            }
                        }),
                        _ => false,
                    };
                    if should_strip {
                        patches.delete(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    }
                }
            }
            Event::End(_) => {
                if let Some((rd, start)) = remove_depth
                    && depth == rd
                {
                    patches.delete(ByteSpan { start, end: ev_end });
                    remove_depth = None;
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    let stripped = patches
        .apply(ppr_xml)
        .unwrap_or_else(|_| ppr_xml.to_string());
    let mut check_reader = Reader::from_str(&stripped);
    let mut has_child = false;
    let mut d = 0usize;
    while let Ok(ev) = check_reader.read_event() {
        match ev {
            Event::Eof => break,
            Event::Start(_) => {
                d += 1;
                if d > 1 {
                    has_child = true;
                    break;
                }
            }
            Event::Empty(_) => {
                if d >= 1 {
                    has_child = true;
                    break;
                }
            }
            Event::End(_) => d = d.saturating_sub(1),
            _ => {}
        }
    }
    if has_child { stripped } else { String::new() }
}

fn reopen_ins_with_fresh_id(open_tag: &str, fresh_id: u64) -> String {
    let mut patches = PatchSet::new();
    let mut found_id = false;
    for (name, val_start, val_end) in crate::commands::collect_open_tag_attr_value_spans(open_tag) {
        if name == "w:id" {
            patches.replace(
                ByteSpan {
                    start: val_start,
                    end: val_end,
                },
                fresh_id.to_string(),
            );
            found_id = true;
            break;
        }
    }
    if found_id {
        patches
            .apply(open_tag)
            .unwrap_or_else(|_| open_tag.to_string())
    } else if let Some(prefix) = open_tag.strip_suffix('>') {
        format!(r#"{prefix} w:id="{fresh_id}">"#)
    } else {
        open_tag.to_string()
    }
}

pub const ZOTERO_WAL_UNCHECKPOINTED_WARNING: &str = "zotero.sqlite has an uncheckpointed -wal while opened with immutable=1 fallback so recently imported items may not appear yet";

#[derive(Debug, Serialize)]
pub struct CiteInjectReport {
    pub part: String,
    pub para_index: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note_id: Option<u64>,
    pub note_index: u64,
    pub citation_id: Option<String>,
    pub mode: CitationInsertMode,
    pub keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uris: Vec<String>,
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

pub fn list_zotero_libraries(
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
) -> Result<(String, Vec<ZoteroLibraryInfo>), String> {
    let backend = ZoteroSqliteBackend::discover_and_open(explicit_db, config_override)
        .map_err(|e| e.to_string())?;
    let libs = backend.list_libraries().map_err(|e| e.to_string())?;
    Ok((backend.db_path().display().to_string(), libs))
}

pub fn cmd_cite_list_libraries(
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    json_out: bool,
) -> Result<(), String> {
    let (db_path, libs) = list_zotero_libraries(explicit_db, config_override)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&libs).map_err(|e| e.to_string())?
        );
    } else {
        println!("Found {} library(ies) in {}:", libs.len(), db_path);
        for lib in &libs {
            let group_note = lib
                .group_id
                .map(|gid| format!(", groupID={gid}"))
                .unwrap_or_default();
            println!(
                "  [libraryID={}] {} (type={}{}, items={})",
                lib.library_id, lib.name, lib.lib_type, group_note, lib.item_count
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn search_citations_data_with_bbt_and_library(
    query: &str,
    limit: usize,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    filter: &ZoteroSearchFilter,
    use_bbt: bool,
    bbt_endpoint: Option<&str>,
    library: Option<&str>,
) -> Result<(String, Vec<BibEntry>), String> {
    let (source_path, hits, _) = search_citations_data_with_bbt_library_and_wal(
        query,
        limit,
        explicit_db,
        config_override,
        bib_file,
        filter,
        use_bbt,
        bbt_endpoint,
        library,
    )?;
    Ok((source_path, hits))
}

#[allow(clippy::too_many_arguments)]
pub fn search_citations_data_with_bbt_library_and_wal(
    query: &str,
    limit: usize,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    filter: &ZoteroSearchFilter,
    use_bbt: bool,
    bbt_endpoint: Option<&str>,
    library: Option<&str>,
) -> Result<(String, Vec<BibEntry>, bool), String> {
    let clean_library = library.map(str::trim).filter(|s| !s.is_empty());
    if explicit_db.is_some() && bib_file.is_some() {
        return Err("cannot combine --db with --bib".to_string());
    }
    if use_bbt {
        if bib_file.is_some() {
            return Err("cannot combine --bbt with --bib".to_string());
        }
        let has_sqlite_filters = filter.collection.is_some()
            || !filter.tags.is_empty()
            || !filter.item_types.is_empty()
            || clean_library.is_some();
        if !has_sqlite_filters {
            let client = BbtClient::new(
                bbt_endpoint.unwrap_or(DEFAULT_BBT_ENDPOINT),
                Duration::from_millis(DEFAULT_BBT_TIMEOUT_MS),
            );
            match client.search_entries(query, limit) {
                Ok(hits) => return Ok((format!("bbt:{}", client.endpoint()), hits, false)),
                Err(bbt_err) => {
                    let backend = ZoteroSqliteBackend::discover_and_open(explicit_db, config_override)
                        .map_err(|sql_err| {
                            format!("Better BibTeX RPC failed ({bbt_err}); SQLite fallback failed: {sql_err}")
                        })?;
                    let hits = backend
                        .search_entries_in_library(query, limit, filter, clean_library)
                        .map_err(|sql_err| {
                            format!("Better BibTeX RPC failed ({bbt_err}); SQLite fallback failed: {sql_err}")
                        })?;
                    return Ok((
                        backend.db_path().display().to_string(),
                        hits,
                        backend.wal_uncheckpointed_warning(),
                    ));
                }
            }
        }
    }
    if let Some(bib_path) = bib_file {
        if filter.collection.is_some() || !filter.tags.is_empty() || clean_library.is_some() {
            return Err(
                "--collection, --tag, and --library/--group filters require a Zotero SQLite database (not --bib)"
                    .to_string(),
            );
        }
        let backend = BibFileBackend::open(bib_path).map_err(|e| e.to_string())?;
        let pre_limit = if filter.item_types.is_empty() {
            limit
        } else {
            usize::MAX
        };
        let mut hits = backend.search_entries(query, pre_limit);
        if !filter.item_types.is_empty() {
            let wanted: Vec<String> = filter
                .item_types
                .iter()
                .map(|t| normalize_bib_csl_item_type(t))
                .filter(|t| !t.is_empty())
                .collect();
            hits.retain(|e| {
                let ty = e
                    .csl_json
                    .get("type")
                    .and_then(|v| v.as_str())
                    .map(normalize_bib_csl_item_type)
                    .unwrap_or_default();
                wanted.iter().any(|w| w == &ty)
            });
            hits.truncate(limit);
        }
        return Ok((backend.path().display().to_string(), hits, false));
    }
    let backend = ZoteroSqliteBackend::discover_and_open(explicit_db, config_override)
        .map_err(|e| e.to_string())?;
    let hits = backend
        .search_entries_in_library(query, limit, filter, clean_library)
        .map_err(|e| e.to_string())?;
    Ok((
        backend.db_path().display().to_string(),
        hits,
        backend.wal_uncheckpointed_warning(),
    ))
}

pub fn cmd_cite_db_info_with_opts(
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    list_libraries: bool,
    json_out: bool,
) -> Result<(), String> {
    let backend = ZoteroSqliteBackend::discover_and_open(explicit_db, config_override)
        .map_err(|e| e.to_string())?;
    let info = backend.db_info().map_err(|e| e.to_string())?;

    if list_libraries {
        let libs = backend.list_libraries().map_err(|e| e.to_string())?;
        if json_out {
            #[derive(Serialize)]
            struct DbInfoWithLibraries {
                #[serde(flatten)]
                info: wordx_cite::ZoteroDbInfo,
                libraries: Vec<ZoteroLibraryInfo>,
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&DbInfoWithLibraries {
                    info,
                    libraries: libs
                })
                .map_err(|e| e.to_string())?
            );
            return Ok(());
        }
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
        println!("WAL Snapshot  : {}", info.wal_snapshot);
        if info.wal_uncheckpointed_warning {
            println!("WAL Warning   : {}", info.wal_uncheckpointed_warning);
        }
        println!("Libraries     : {}", libs.len());
        for lib in &libs {
            let group_note = lib
                .group_id
                .map(|gid| format!(", groupID={gid}"))
                .unwrap_or_default();
            println!(
                "  - [libraryID={}] {} (type={}{}, items={})",
                lib.library_id, lib.name, lib.lib_type, group_note, lib.item_count
            );
        }
        return Ok(());
    }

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
        println!("WAL Snapshot  : {}", info.wal_snapshot);
        if info.wal_uncheckpointed_warning {
            println!("WAL Warning   : {}", info.wal_uncheckpointed_warning);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_cite_search_with_bbt_and_library(
    query: &str,
    limit: usize,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    filter: &ZoteroSearchFilter,
    use_bbt: bool,
    bbt_endpoint: Option<&str>,
    library: Option<&str>,
    list_libraries: bool,
    json_out: bool,
) -> Result<(), String> {
    if list_libraries {
        return cmd_cite_list_libraries(explicit_db, config_override, json_out);
    }
    let (source_path, hits, wal_warning) = search_citations_data_with_bbt_library_and_wal(
        query,
        limit,
        explicit_db,
        config_override,
        bib_file,
        filter,
        use_bbt,
        bbt_endpoint,
        library,
    )?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&hits).map_err(|e| e.to_string())?
        );
    } else {
        if wal_warning {
            eprintln!("[WARNING] {ZOTERO_WAL_UNCHECKPOINTED_WARNING}");
        }
        println!(
            "Found {} item(s) in {}:",
            hits.len(),
            escape_terminal_text(&source_path)
        );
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
            let pmid = entry
                .csl_json
                .get("PMID")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let arxiv = entry
                .csl_json
                .get("arXiv")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let citekey = entry
                .csl_json
                .get("citation-key")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let group_uri_note = if entry.uri.contains("/groups/") {
                format!(" uri:{}", escape_terminal_text(&entry.uri))
            } else {
                String::new()
            };
            println!(
                "  [{}] {} ({}) - {}{}{}{}{}{}{}",
                escape_terminal_text(&entry.key),
                escape_terminal_text(&entry.first_author),
                escape_terminal_text(&entry.year),
                escape_terminal_text(&entry.title),
                if journal.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", escape_terminal_text(journal))
                },
                if doi.is_empty() {
                    String::new()
                } else {
                    format!(" doi:{}", escape_terminal_text(doi))
                },
                if pmid.is_empty() {
                    String::new()
                } else {
                    format!(" pmid:{}", escape_terminal_text(pmid))
                },
                if arxiv.is_empty() {
                    String::new()
                } else {
                    format!(" arxiv:{}", escape_terminal_text(arxiv))
                },
                if citekey.is_empty() {
                    String::new()
                } else {
                    format!(" @{}", escape_terminal_text(citekey))
                },
                group_uri_note
            );
        }
    }
    Ok(())
}

fn is_csl_locator_label(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "page"
            | "p"
            | "p."
            | "chapter"
            | "chap"
            | "chap."
            | "ch."
            | "section"
            | "sec"
            | "sec."
            | "§"
            | "figure"
            | "fig"
            | "fig."
            | "table"
            | "tab"
            | "tab."
            | "volume"
            | "vol"
            | "vol."
            | "equation"
            | "eq"
            | "eq."
            | "line"
            | "l."
            | "note"
            | "n."
            | "paragraph"
            | "para"
            | "para."
            | "part"
            | "pt"
            | "pt."
            | "appendix"
            | "app"
            | "app."
            | "book"
            | "column"
            | "folio"
            | "issue"
            | "opus"
            | "sub verbo"
            | "verse"
    )
}

pub fn resolve_inject_display_and_locator_label(
    display: Option<&str>,
    label: Option<&str>,
    locator: Option<&str>,
    locator_label: Option<&str>,
) -> (Option<String>, Option<String>) {
    let clean_display = display
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let clean_loc_lbl = locator_label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let clean_label = label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let has_locator = locator.is_some_and(|s| !s.trim().is_empty());

    if let Some(d) = clean_display {
        return (Some(d), clean_loc_lbl.or(clean_label));
    }
    if let Some(ll) = clean_loc_lbl {
        return (clean_label, Some(ll));
    }
    if has_locator
        && let Some(ref lbl) = clean_label
        && is_csl_locator_label(lbl)
    {
        return (None, Some(lbl.clone()));
    }
    (clean_label, None)
}

fn normalize_spec_value(
    mut v: serde_json::Value,
    allow_empty_key: bool,
) -> Result<CitationItemSpec, String> {
    if let Some(obj) = v.as_object_mut() {
        let mut raw_key = obj
            .get("key")
            .and_then(|val| val.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if raw_key.is_none() {
            for alias in ["citation-key", "citationKey", "citekey", "citeKey", "id"] {
                if let Some(val) = obj
                    .get(alias)
                    .and_then(|val| val.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    raw_key = Some(val.to_string());
                    break;
                }
            }
        }
        let final_key = raw_key.unwrap_or_default();
        if !allow_empty_key && final_key.is_empty() {
            return Err(
                "citation item spec JSON object is missing non-empty 'key' (or 'citation-key')"
                    .to_string(),
            );
        }
        obj.insert("key".to_string(), serde_json::Value::String(final_key));
    }
    serde_json::from_value(v).map_err(|e| format!("invalid citation item spec JSON: {e}"))
}

fn parse_item_specs_json_impl(
    raw: &str,
    allow_empty_key: bool,
) -> Result<Vec<CitationItemSpec>, String> {
    let trimmed = raw.trim();
    let val: serde_json::Value = serde_json::from_str(trimmed)
        .map_err(|e| format!("invalid citation item specs JSON: {e}"))?;
    match val {
        serde_json::Value::Object(_) => Ok(vec![normalize_spec_value(val, allow_empty_key)?]),
        serde_json::Value::Array(arr) => {
            if arr.is_empty() {
                return Err("item_specs JSON array must not be empty".to_string());
            }
            arr.into_iter()
                .map(|item| normalize_spec_value(item, allow_empty_key))
                .collect()
        }
        _ => Err("invalid citation item specs JSON: expected object or array".to_string()),
    }
}

pub fn parse_item_specs_json(raw: &str) -> Result<Vec<CitationItemSpec>, String> {
    parse_item_specs_json_impl(raw, false)
}

pub fn parse_update_attrs_json(raw: &str) -> Result<Vec<CitationItemSpec>, String> {
    parse_item_specs_json_impl(raw, true)
}

pub fn build_inject_item_specs(
    keys: &[String],
    locator: Option<&str>,
    locator_label: Option<&str>,
    prefix: Option<&str>,
    suffix: Option<&str>,
    suppress_author: bool,
    item_specs_json: Option<&str>,
) -> Result<(Vec<String>, Vec<CitationItemSpec>), String> {
    if let Some(raw) = item_specs_json.map(str::trim).filter(|s| !s.is_empty()) {
        let parsed = parse_item_specs_json_impl(raw, !keys.is_empty())?;
        if parsed.is_empty() {
            return Err("item_specs JSON must contain at least one item".to_string());
        }
        let eff_keys = if keys.is_empty() {
            parsed.iter().map(|s| s.key.clone()).collect()
        } else {
            keys.to_vec()
        };
        return Ok((eff_keys, parsed));
    }

    let specs: Vec<CitationItemSpec> = keys
        .iter()
        .map(|k| CitationItemSpec {
            key: k.clone(),
            locator: locator.map(str::to_string),
            label: locator_label.map(str::to_string),
            prefix: prefix.map(str::to_string),
            suffix: suffix.map(str::to_string),
            suppress_author,
        })
        .collect();
    Ok((keys.to_vec(), specs))
}

#[allow(clippy::too_many_arguments)]
pub fn apply_cite_inject_with_specs(
    pkg: &mut DocxPackage,
    para: Option<&str>,
    anchor: Option<&str>,
    after: Option<&str>,
    keys: &[String],
    display_override: Option<&str>,
    item_specs: &[CitationItemSpec],
    mode: CitationInsertMode,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    style_id: Option<&str>,
    superscript: bool,
    track: bool,
    author: &str,
) -> Result<CiteInjectReport, String> {
    apply_cite_inject_targeted(
        pkg,
        None,
        None,
        None,
        None,
        None,
        para,
        anchor,
        after,
        keys,
        display_override,
        item_specs,
        mode,
        explicit_db,
        config_override,
        bib_file,
        style_id,
        superscript,
        track,
        author,
    )
}

fn resolve_target_part_path(part: Option<&str>) -> Result<&'static str, String> {
    match part.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok("word/document.xml"),
        Some(raw) => match raw.to_ascii_lowercase().as_str() {
            "body" | "document" | "word/document.xml" => Ok("word/document.xml"),
            "footnotes" | "footnote" | "word/footnotes.xml" => Ok("word/footnotes.xml"),
            "endnotes" | "endnote" | "word/endnotes.xml" => Ok("word/endnotes.xml"),
            _ => Err(format!(
                "unsupported citation --part '{raw}' (expected body|footnotes|endnotes)"
            )),
        },
    }
}

fn locate_note_span(xml: &str, part_path: &str, note_id: u64) -> Result<ByteSpan, String> {
    let tag_name = if part_path == "word/endnotes.xml" {
        "w:endnote"
    } else {
        "w:footnote"
    };
    let id_str = note_id.to_string();
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut active_start: Option<(usize, bool)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| e.to_string())?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.name().as_ref() == tag_name => {
                let mut id_match = false;
                let mut is_separator = false;
                for attr in e.attributes().flatten() {
                    let val = decode_attr_lossy(&attr);
                    if attr.key.as_ref() == "w:id" && val == id_str {
                        id_match = true;
                    } else if attr.key.as_ref() == "w:type"
                        && (val.eq_ignore_ascii_case("separator")
                            || val.eq_ignore_ascii_case("continuationSeparator"))
                    {
                        is_separator = true;
                    }
                }
                if id_match {
                    active_start = Some((ev_start, is_separator));
                }
            }
            Event::End(ref e) if e.name().as_ref() == tag_name => {
                if let Some((st, is_sep)) = active_start.take() {
                    if is_sep {
                        return Err(format!(
                            "note w:id='{note_id}' in {part_path} is a separator note"
                        ));
                    }
                    return Ok(ByteSpan {
                        start: st,
                        end: ev_end,
                    });
                }
            }
            _ => {}
        }
    }
    Err(format!("note w:id='{note_id}' not found in {part_path}"))
}

fn find_enclosing_note_id(xml: &str, part_path: &str, para_span: ByteSpan) -> Option<u64> {
    if part_path == "word/document.xml" {
        return None;
    }
    let tag_name = if part_path == "word/endnotes.xml" {
        "w:endnote"
    } else {
        "w:footnote"
    };
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut active: Option<(usize, Option<u64>)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(ev) => ev,
            Err(_) => break,
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.name().as_ref() == tag_name => {
                let mut id_val = None;
                for attr in e.attributes().flatten() {
                    if attr.key.as_ref() == "w:id" {
                        id_val = decode_attr_lossy(&attr).trim().parse::<u64>().ok();
                    }
                }
                active = Some((ev_start, id_val));
            }
            Event::End(ref e) if e.name().as_ref() == tag_name => {
                if let Some((st, id_val)) = active.take()
                    && st <= para_span.start
                    && para_span.end <= ev_end
                {
                    return id_val;
                }
            }
            _ => {}
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub fn apply_cite_inject_targeted(
    pkg: &mut DocxPackage,
    target_part: Option<&str>,
    note_id: Option<u64>,
    table: Option<usize>,
    row: Option<usize>,
    col: Option<usize>,
    para: Option<&str>,
    anchor: Option<&str>,
    after: Option<&str>,
    keys: &[String],
    display_override: Option<&str>,
    item_specs: &[CitationItemSpec],
    mode: CitationInsertMode,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    style_id: Option<&str>,
    superscript: bool,
    track: bool,
    author: &str,
) -> Result<CiteInjectReport, String> {
    apply_cite_inject_with_bbt(
        pkg,
        target_part,
        note_id,
        table,
        row,
        col,
        para,
        anchor,
        after,
        keys,
        display_override,
        item_specs,
        mode,
        explicit_db,
        config_override,
        bib_file,
        false,
        None,
        style_id,
        superscript,
        track,
        author,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn apply_cite_inject_with_bbt(
    pkg: &mut DocxPackage,
    target_part: Option<&str>,
    note_id: Option<u64>,
    table: Option<usize>,
    row: Option<usize>,
    col: Option<usize>,
    para: Option<&str>,
    anchor: Option<&str>,
    after: Option<&str>,
    keys: &[String],
    display_override: Option<&str>,
    item_specs: &[CitationItemSpec],
    mode: CitationInsertMode,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    use_bbt: bool,
    bbt_endpoint: Option<&str>,
    style_id: Option<&str>,
    superscript: bool,
    track: bool,
    author: &str,
) -> Result<CiteInjectReport, String> {
    apply_cite_inject_with_bbt_and_library(
        pkg,
        target_part,
        note_id,
        table,
        row,
        col,
        para,
        anchor,
        after,
        keys,
        display_override,
        item_specs,
        mode,
        explicit_db,
        config_override,
        bib_file,
        use_bbt,
        bbt_endpoint,
        None,
        None,
        style_id,
        superscript,
        track,
        author,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn apply_cite_inject_with_bbt_and_library(
    pkg: &mut DocxPackage,
    target_part: Option<&str>,
    note_id: Option<u64>,
    table: Option<usize>,
    row: Option<usize>,
    col: Option<usize>,
    para: Option<&str>,
    anchor: Option<&str>,
    after: Option<&str>,
    keys: &[String],
    display_override: Option<&str>,
    item_specs: &[CitationItemSpec],
    mode: CitationInsertMode,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    use_bbt: bool,
    bbt_endpoint: Option<&str>,
    sqlite_fallback_denied: Option<&str>,
    library: Option<&str>,
    style_id: Option<&str>,
    superscript: bool,
    track: bool,
    author: &str,
) -> Result<CiteInjectReport, String> {
    let clean_library = library.map(str::trim).filter(|s| !s.is_empty());
    let part_path = resolve_target_part_path(target_part)?;
    let table_cell = match (table, row, col) {
        (None, None, None) => None,
        (Some(t), Some(r), Some(c)) => Some((t, r, c)),
        _ => {
            return Err(
                "table cell target requires all three of --table <IDX>, --row <IDX>, and --col <IDX>"
                    .to_string(),
            );
        }
    };
    if table_cell.is_some() && (note_id.is_some() || para.is_some() || anchor.is_some()) {
        return Err(
            "cannot combine --table/--row/--col with --note-id, --para, or --anchor".to_string(),
        );
    }
    if note_id.is_some() && part_path == "word/document.xml" {
        return Err("--note-id requires --part footnotes or --part endnotes".to_string());
    }
    if part_path != "word/document.xml"
        && note_id.is_none()
        && para.is_none()
        && anchor.is_none()
        && table_cell.is_none()
    {
        return Err(format!(
            "when targeting {part_path}, specify --note-id <ID> (or --para/--anchor)"
        ));
    }
    if !pkg.has_part(part_path) {
        return Err(format!("document has no {part_path}"));
    }

    let eff_keys: Vec<String> = if keys.is_empty() && !item_specs.is_empty() {
        item_specs.iter().map(|s| s.key.clone()).collect()
    } else {
        keys.to_vec()
    };
    if eff_keys.is_empty() {
        return Err("must specify at least one citation key (--keys KEY1,KEY2)".to_string());
    }

    if explicit_db.is_some() && bib_file.is_some() {
        return Err("cannot combine --db with --bib".to_string());
    }
    if use_bbt && bib_file.is_some() {
        return Err("cannot combine --bbt with --bib".to_string());
    }
    if clean_library.is_some() && bib_file.is_some() {
        return Err("--library/--group requires a Zotero SQLite database (not --bib)".to_string());
    }
    let key_refs: Vec<&str> = eff_keys.iter().map(String::as_str).collect();
    let (source_db, entries): (String, Vec<BibEntry>) = if let Some(bib_path) = bib_file {
        let backend = BibFileBackend::open(bib_path).map_err(|e| e.to_string())?;
        let items = backend.get_by_keys(&key_refs).map_err(|e| e.to_string())?;
        (backend.path().display().to_string(), items)
    } else if use_bbt && clean_library.is_none() {
        let client = BbtClient::new(
            bbt_endpoint.unwrap_or(DEFAULT_BBT_ENDPOINT),
            Duration::from_millis(DEFAULT_BBT_TIMEOUT_MS),
        );
        match client.resolve_citekeys(&key_refs) {
            Ok(items) => (format!("bbt:{}", client.endpoint()), items),
            Err(bbt_err) => {
                if let Some(denied) = sqlite_fallback_denied {
                    return Err(denied.to_string());
                }
                let backend = ZoteroSqliteBackend::discover_and_open(explicit_db, config_override)
                    .map_err(|sql_err| {
                        format!("Better BibTeX RPC failed ({bbt_err}); SQLite fallback failed: {sql_err}")
                    })?;
                let items = backend
                    .get_by_keys_in_library(&key_refs, clean_library)
                    .map_err(|sql_err| {
                        format!(
                            "Better BibTeX RPC failed ({bbt_err}); SQLite fallback failed: {sql_err}"
                        )
                    })?;
                (backend.db_path().display().to_string(), items)
            }
        }
    } else {
        let backend = ZoteroSqliteBackend::discover_and_open(explicit_db, config_override)
            .map_err(|e| e.to_string())?;
        let items = backend
            .get_by_keys_in_library(&key_refs, clean_library)
            .map_err(|e| e.to_string())?;
        (backend.db_path().display().to_string(), items)
    };

    let resolved_items: Vec<ResolvedCitationItem> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let matched = item_specs
                .iter()
                .find(|s| {
                    let sk = clean_cite_spec_key(&s.key);
                    !sk.is_empty()
                        && (sk == e.key
                            || s.key.trim() == e.uri
                            || e.csl_json
                                .get("citation-key")
                                .and_then(|v| v.as_str())
                                .is_some_and(|ck| ck == sk))
                })
                .cloned()
                .or_else(|| {
                    if item_specs.len() == entries.len() {
                        Some(item_specs[i].clone())
                    } else if item_specs.len() == 1 && item_specs[0].key.trim().is_empty() {
                        Some(item_specs[0].clone())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| CitationItemSpec {
                    key: e.key.clone(),
                    ..Default::default()
                });
            ResolvedCitationItem {
                entry: e.clone(),
                spec: matched,
            }
        })
        .collect();

    let has_rich_specs = resolved_items.iter().any(|r| {
        r.spec
            .locator
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || r.spec
                .prefix
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || r.spec
                .suffix
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || r.spec.suppress_author
    });

    let doc_xml = pkg.read_part_string(part_path).map_err(|e| e.to_string())?;
    let index = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;

    let (target_para, resolved_note_id) = if let Some((t_idx, r_idx, c_idx)) = table_cell {
        let tbl = index.tables.get(t_idx).ok_or_else(|| {
            format!(
                "table index {t_idx} out of range (0..{}) in {part_path}",
                index.tables.len()
            )
        })?;
        let rows = parse_table_structure(&doc_xml, tbl.span).map_err(|e| e.to_string())?;
        let row_span = rows.get(r_idx).ok_or_else(|| {
            format!(
                "row index {r_idx} out of range (0..{}) in table {t_idx}",
                rows.len()
            )
        })?;
        let cell = row_span.cells.get(c_idx).ok_or_else(|| {
            format!(
                "col index {c_idx} out of range (0..{}) in row {r_idx} of table {t_idx}",
                row_span.cells.len()
            )
        })?;
        let mut chosen_span = cell.paragraph_spans.last().copied();
        if let Some(needle) = after.filter(|s| !s.is_empty()) {
            for p_sp in &cell.paragraph_spans {
                let clusters = extract_editable_clusters_with_context(
                    &doc_xml,
                    *p_sp,
                    false,
                    index.incoming_complex_fields(p_sp.start),
                )
                .map_err(|e| e.to_string())?;
                if clusters.iter().any(|c| c.combined_text.contains(needle)) {
                    chosen_span = Some(*p_sp);
                    break;
                }
            }
        }
        let target_sp = chosen_span
            .ok_or_else(|| format!("table {t_idx} row {r_idx} col {c_idx} has no paragraph"))?;
        let found = index
            .paragraphs
            .iter()
            .find(|p| p.span == target_sp)
            .ok_or_else(|| "internal table paragraph span mismatch".to_string())?;
        let enclosing_nid = find_enclosing_note_id(&doc_xml, part_path, found.span);
        (found, enclosing_nid)
    } else if let Some(nid) = note_id {
        let note_span = locate_note_span(&doc_xml, part_path, nid)?;
        let note_paras: Vec<&wordx_span::ParagraphSpan> = index
            .paragraphs
            .iter()
            .filter(|p| p.span.start >= note_span.start && p.span.end <= note_span.end)
            .collect();
        if note_paras.is_empty() {
            return Err(format!(
                "note w:id='{nid}' in {part_path} has no paragraphs"
            ));
        }
        let found = if para.is_some() {
            let selector = ParaSelector::from_args(para, None).map_err(|e| e.to_string())?;
            let p = resolve_paragraph(&index, &selector).map_err(|e| e.to_string())?;
            if p.span.start < note_span.start || p.span.end > note_span.end {
                return Err(format!(
                    "paragraph p{} does not reside inside note w:id='{nid}'",
                    p.index
                ));
            }
            p
        } else if let Some(anchor_needle) = anchor.map(str::trim).filter(|s| !s.is_empty()) {
            let mut matched = None;
            for p in &note_paras {
                let clusters = extract_editable_clusters_with_context(
                    &doc_xml,
                    p.span,
                    false,
                    index.incoming_complex_fields(p.span.start),
                )
                .map_err(|e| e.to_string())?;
                if clusters
                    .iter()
                    .any(|c| c.combined_text.contains(anchor_needle))
                {
                    matched = Some(*p);
                    break;
                }
            }
            matched.ok_or_else(|| {
                format!("anchor '{anchor_needle}' not found inside note w:id='{nid}'")
            })?
        } else if let Some(needle) = after.filter(|s| !s.is_empty()) {
            let mut matched = None;
            for p in &note_paras {
                let clusters = extract_editable_clusters_with_context(
                    &doc_xml,
                    p.span,
                    false,
                    index.incoming_complex_fields(p.span.start),
                )
                .map_err(|e| e.to_string())?;
                if clusters.iter().any(|c| c.combined_text.contains(needle)) {
                    matched = Some(*p);
                    break;
                }
            }
            let last_note = *note_paras
                .last()
                .ok_or_else(|| format!("note w:id='{nid}' contains no paragraphs"))?;
            matched.unwrap_or(last_note)
        } else {
            *note_paras
                .last()
                .ok_or_else(|| format!("note w:id='{nid}' contains no paragraphs"))?
        };
        (found, Some(nid))
    } else {
        let selector = ParaSelector::from_args(para, anchor).map_err(|e| e.to_string())?;
        let p = resolve_paragraph(&index, &selector).map_err(|e| e.to_string())?;
        let enclosing_nid = find_enclosing_note_id(&doc_xml, part_path, p.span);
        (p, enclosing_nid)
    };

    let note_index = if part_path == "word/document.xml" {
        0
    } else {
        resolved_note_id.unwrap_or(1)
    };

    let tpl = extract_para_style_template(target_para.span.slice(&doc_xml));
    let display_label = display_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if mode == CitationInsertMode::Live && !superscript && has_rich_specs {
                let json_items: Vec<serde_json::Value> = resolved_items
                    .iter()
                    .enumerate()
                    .map(|(i, item)| resolved_item_to_citation_item(item, i + 1))
                    .collect();
                format_author_year_items(&json_items)
            } else {
                default_display_label(&entries, mode)
            }
        });

    let (citation_id, raw_cite_xml) = match mode {
        CitationInsertMode::Live => {
            let cid = generate_citation_id();
            let xml = ZoteroLiveBuilder::build_field_xml_with_specs_and_note_index(
                &cid,
                &resolved_items,
                &display_label,
                superscript,
                &tpl.run_style,
                note_index,
            )
            .map_err(|e| e.to_string())?;
            (Some(cid), xml)
        }
        CitationInsertMode::Placeholder => (
            None,
            ZoteroPlaceholderBackend::build_placeholder_xml_styled(
                &entries,
                &display_label,
                &tpl.run_style,
            ),
        ),
        CitationInsertMode::EndnoteTemp => (
            None,
            if display_override.is_some_and(|s| !s.trim().is_empty()) {
                RunBuilder::from_style(&display_label, &tpl.run_style).build_xml()
            } else {
                EndnoteTempBuilder::build_temp_xml_styled(&entries, &tpl.run_style)
                    .map_err(|e| e.to_string())?
            },
        ),
    };

    let opts = EditOptions {
        track_changes: track,
        author: author.to_string(),
        date_iso: None,
        mode: RichMode::Markup,
        allow_citation_delete: false,
        word_diff: true,
        preserve_heading_props: false,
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
        let clusters = extract_editable_clusters_with_context(
            &doc_xml,
            target_para.span,
            false,
            index.incoming_complex_fields(target_para.span.start),
        )
        .map_err(|e| e.to_string())?;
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
        let mut next_rev_id = index.revision_stats.max_id + 1;
        if mode == CitationInsertMode::Live {
            if let Some(ref ins) = cluster.ins_wrapper {
                let at_ins_end = right_text.is_empty()
                    && run.run_span.end + "</w:ins>".len() == ins.ins_span.end;
                let mut rebuilt = String::new();
                if !left_text.is_empty() {
                    rebuilt.push_str(&format!(
                        "<w:r>{rpr}<w:t{}>{}</w:t></w:r>",
                        space_preserve_attr(left_text),
                        escape_xml_text(left_text)
                    ));
                }
                if at_ins_end {
                    rebuilt.push_str("</w:ins>");
                    rebuilt.push_str(&raw_cite_xml);
                    patches.replace(
                        ByteSpan {
                            start: run.run_span.start,
                            end: ins.ins_span.end,
                        },
                        rebuilt,
                    );
                } else {
                    let reopened = reopen_ins_with_fresh_id(&ins.open_tag, next_rev_id);
                    next_rev_id += 1;
                    let _ = next_rev_id;
                    rebuilt.push_str("</w:ins>");
                    rebuilt.push_str(&raw_cite_xml);
                    rebuilt.push_str(&reopened);
                    if !right_text.is_empty() {
                        rebuilt.push_str(&format!(
                            "<w:r>{rpr}<w:t{}>{}</w:t></w:r>",
                            space_preserve_attr(right_text),
                            escape_xml_text(right_text)
                        ));
                    }
                    patches.replace(run.run_span, rebuilt);
                }
            } else {
                let mut rebuilt = String::new();
                if !left_text.is_empty() {
                    rebuilt.push_str(&format!(
                        "<w:r>{rpr}<w:t{}>{}</w:t></w:r>",
                        space_preserve_attr(left_text),
                        escape_xml_text(left_text)
                    ));
                }
                rebuilt.push_str(&raw_cite_xml);
                if !right_text.is_empty() {
                    rebuilt.push_str(&format!(
                        "<w:r>{rpr}<w:t{}>{}</w:t></w:r>",
                        space_preserve_attr(right_text),
                        escape_xml_text(right_text)
                    ));
                }
                patches.replace(run.run_span, rebuilt);
            }
        } else {
            let cite_fragment = if let Some(ref mut builder) = tb {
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
        }
    } else {
        let p_xml = target_para.span.slice(&doc_xml);
        let cite_fragment = if mode == CitationInsertMode::Live {
            raw_cite_xml
        } else if let Some(ref mut builder) = tb {
            builder
                .wrap_insertion(&raw_cite_xml)
                .map_err(|e| e.to_string())?
        } else {
            raw_cite_xml
        };
        if let Some(rel_close) = p_xml.rfind("</w:p>") {
            patches.insert_at(target_para.span.start + rel_close, cite_fragment);
        } else if p_xml.ends_with("/>") {
            patches.replace(
                ByteSpan {
                    start: target_para.span.end - 2,
                    end: target_para.span.end,
                },
                format!(">{cite_fragment}</w:p>"),
            );
        } else {
            return Err(format!("paragraph p{} missing </w:p>", target_para.index));
        }
    }

    let updated_doc = patches.apply(&doc_xml).map_err(|e| e.to_string())?;
    pkg.set_part_string(part_path, &updated_doc);

    let custom_props_updated = if mode == CitationInsertMode::Live {
        ensure_pkg_zotero_prefs(pkg, style_id)?
    } else {
        false
    };

    let keys_out: Vec<String> = entries.iter().map(|e| e.key.clone()).collect();
    let uris_out: Vec<String> = entries.into_iter().map(|e| e.uri).collect();
    Ok(CiteInjectReport {
        part: part_path.to_string(),
        para_index: target_para.index,
        note_id: resolved_note_id,
        note_index,
        citation_id,
        mode,
        keys: keys_out,
        uris: uris_out,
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
        CitationInsertMode::EndnoteTemp => EndnoteTempBuilder::format_label(entries)
            .unwrap_or_else(|_| format!("{{{}}}", joined.join("; "))),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_cite_inject_with_bbt_and_library(
    input: &Path,
    output: Option<&Path>,
    target_part: Option<&str>,
    note_id: Option<u64>,
    table: Option<usize>,
    row: Option<usize>,
    col: Option<usize>,
    para: Option<&str>,
    anchor: Option<&str>,
    after: Option<&str>,
    keys: &[String],
    label: Option<&str>,
    display: Option<&str>,
    locator: Option<&str>,
    locator_label: Option<&str>,
    prefix: Option<&str>,
    suffix: Option<&str>,
    suppress_author: bool,
    item_specs_json: Option<&str>,
    mode: CitationInsertMode,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    use_bbt: bool,
    bbt_endpoint: Option<&str>,
    library: Option<&str>,
    style_id: Option<&str>,
    superscript: bool,
    track: bool,
    author: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let (display_override, eff_loc_label) =
        resolve_inject_display_and_locator_label(display, label, locator, locator_label);
    let (eff_keys, specs) = build_inject_item_specs(
        keys,
        locator,
        eff_loc_label.as_deref(),
        prefix,
        suffix,
        suppress_author,
        item_specs_json,
    )?;

    let dest = output.unwrap_or(input);
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let mut rep = apply_cite_inject_with_bbt_and_library(
        &mut pkg,
        target_part,
        note_id,
        table,
        row,
        col,
        para,
        anchor,
        after,
        &eff_keys,
        display_override.as_deref(),
        &specs,
        mode,
        explicit_db,
        config_override,
        bib_file,
        use_bbt,
        bbt_endpoint,
        None,
        library,
        style_id,
        superscript,
        track,
        author,
    )?;

    let dry_run = commit.dry_run;
    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    rep.dry_run = dry_run;
    rep.destination = save_rep.map(|r| r.destination.display().to_string());

    if json_out {
        emit_write_json_with_hashes(&rep, &hashes)?;
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Injected {:?} citation [{}] into {} p{} (note_index={}, {})",
            rep.mode,
            escape_terminal_text(&rep.keys.join(", ")),
            escape_terminal_text(&rep.part),
            rep.para_index,
            rep.note_index,
            escape_terminal_text(&rep.display_label)
        );
        if let Some(ref dest_str) = rep.destination {
            println!("  -> Saved to {}", escape_terminal_text(dest_str));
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
        let tpl =
            wordx_span::style::extract_cloned_para_style_template(target.span.slice(&doc_xml));
        (
            target.span.end,
            target.index + 1,
            strip_heading_props_from_ppr(&tpl.p_pr_xml),
            tpl.run_style,
        )
    } else {
        let offset = find_body_end_insert_offset(&doc_xml)
            .map_err(|e| e.to_string())?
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
                let rels = pkg
                    .read_part_string("_rels/.rels")
                    .map_err(|e| e.to_string())?;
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
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    rep.dry_run = dry_run;
    rep.destination = save_rep.map(|r| r.destination.display().to_string());

    if json_out {
        emit_write_json_with_hashes(&rep, &hashes)?;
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
pub fn apply_cite_edit_with_specs(
    pkg: &mut DocxPackage,
    field: &str,
    append_keys: &[String],
    remove_keys: &[String],
    locator: Option<&str>,
    label: Option<&str>,
    prefix: Option<&str>,
    suffix: Option<&str>,
    suppress_author: bool,
    item_specs_json: Option<&str>,
    update_attrs_json: Option<&str>,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
) -> Result<MutateCitationResult, String> {
    apply_cite_edit_with_specs_in_library(
        pkg,
        field,
        append_keys,
        remove_keys,
        locator,
        label,
        prefix,
        suffix,
        suppress_author,
        item_specs_json,
        update_attrs_json,
        explicit_db,
        config_override,
        bib_file,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn apply_cite_edit_with_specs_in_library(
    pkg: &mut DocxPackage,
    field: &str,
    append_keys: &[String],
    remove_keys: &[String],
    locator: Option<&str>,
    label: Option<&str>,
    prefix: Option<&str>,
    suffix: Option<&str>,
    suppress_author: bool,
    item_specs_json: Option<&str>,
    update_attrs_json: Option<&str>,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    library: Option<&str>,
) -> Result<MutateCitationResult, String> {
    apply_cite_edit_with_specs_in_library_with_opts(
        pkg,
        field,
        append_keys,
        remove_keys,
        locator,
        label,
        prefix,
        suffix,
        suppress_author,
        item_specs_json,
        update_attrs_json,
        explicit_db,
        config_override,
        bib_file,
        library,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn apply_cite_edit_with_specs_in_library_with_opts(
    pkg: &mut DocxPackage,
    field: &str,
    append_keys: &[String],
    remove_keys: &[String],
    locator: Option<&str>,
    label: Option<&str>,
    prefix: Option<&str>,
    suffix: Option<&str>,
    suppress_author: bool,
    item_specs_json: Option<&str>,
    update_attrs_json: Option<&str>,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    library: Option<&str>,
    allow_delete: bool,
) -> Result<MutateCitationResult, String> {
    let clean_library = library.map(str::trim).filter(|s| !s.is_empty());
    if explicit_db.is_some() && bib_file.is_some() {
        return Err("cannot combine --db with --bib".to_string());
    }
    if clean_library.is_some() && bib_file.is_some() {
        return Err("--library/--group requires a Zotero SQLite database (not --bib)".to_string());
    }
    let has_single_attr = locator.is_some()
        || label.is_some()
        || prefix.is_some()
        || suffix.is_some()
        || suppress_author;
    if append_keys.is_empty()
        && remove_keys.is_empty()
        && !has_single_attr
        && item_specs_json.is_none()
        && update_attrs_json.is_none()
    {
        return Err(
            "specify at least one of --append-keys, --remove-keys, --update-attrs, or locator/prefix/suffix/suppress-author"
                .to_string(),
        );
    }

    let parsed_item_specs = match item_specs_json.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => parse_item_specs_json(raw)?,
        None => Vec::new(),
    };
    let mut update_specs = match update_attrs_json.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => parse_update_attrs_json(raw)?,
        None => Vec::new(),
    };

    let eff_append_keys: Vec<String> = if append_keys.is_empty()
        && !parsed_item_specs.is_empty()
        && update_attrs_json.is_none()
        && remove_keys.is_empty()
    {
        Vec::new()
    } else {
        append_keys.to_vec()
    };

    if eff_append_keys.is_empty() && update_specs.is_empty() {
        if !parsed_item_specs.is_empty() {
            update_specs = parsed_item_specs.clone();
        } else if has_single_attr {
            update_specs.push(CitationItemSpec {
                key: String::new(),
                locator: locator.map(str::to_string),
                label: label.map(str::to_string),
                prefix: prefix.map(str::to_string),
                suffix: suffix.map(str::to_string),
                suppress_author,
            });
        }
    } else if eff_append_keys.is_empty() && has_single_attr {
        for spec in &mut update_specs {
            if spec.locator.is_none() {
                spec.locator = locator.map(str::to_string);
            }
            if spec.label.is_none() {
                spec.label = label.map(str::to_string);
            }
            if spec.prefix.is_none() {
                spec.prefix = prefix.map(str::to_string);
            }
            if spec.suffix.is_none() {
                spec.suffix = suffix.map(str::to_string);
            }
            if suppress_author {
                spec.suppress_author = true;
            }
        }
    }

    let append_entries: Vec<BibEntry> = if eff_append_keys.is_empty() {
        Vec::new()
    } else {
        let key_refs: Vec<&str> = eff_append_keys.iter().map(String::as_str).collect();
        if let Some(bib_path) = bib_file {
            let backend = BibFileBackend::open(bib_path).map_err(|e| e.to_string())?;
            backend.get_by_keys(&key_refs).map_err(|e| e.to_string())?
        } else {
            let backend = ZoteroSqliteBackend::discover_and_open(explicit_db, config_override)
                .map_err(|e| e.to_string())?;
            backend
                .get_by_keys_in_library(&key_refs, clean_library)
                .map_err(|e| e.to_string())?
        }
    };

    let append_items: Vec<ResolvedCitationItem> = append_entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let matched = parsed_item_specs
                .iter()
                .find(|s| {
                    let sk = clean_cite_spec_key(&s.key);
                    !sk.is_empty()
                        && (sk == e.key
                            || s.key.trim() == e.uri
                            || e.csl_json
                                .get("citation-key")
                                .and_then(|v| v.as_str())
                                .is_some_and(|ck| ck == sk))
                })
                .cloned()
                .or_else(|| {
                    if parsed_item_specs.len() == append_entries.len() {
                        Some(parsed_item_specs[i].clone())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| CitationItemSpec {
                    key: e.key.clone(),
                    locator: locator.map(str::to_string),
                    label: label.map(str::to_string),
                    prefix: prefix.map(str::to_string),
                    suffix: suffix.map(str::to_string),
                    suppress_author,
                });
            ResolvedCitationItem {
                entry: e.clone(),
                spec: matched,
            }
        })
        .collect();

    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let target_num = field.trim().parse::<usize>().ok();
    let trimmed_field = field.trim();
    let run_style: RunStyle = idx
        .fields
        .iter()
        .find(|f| {
            if let Some(num) = target_num {
                f.index == num
            } else {
                f.instr_text
                    .split("CSL_CITATION")
                    .nth(1)
                    .and_then(|rest| serde_json::from_str::<serde_json::Value>(rest.trim()).ok())
                    .and_then(|v| {
                        v.get("citationID")
                            .and_then(|c| c.as_str())
                            .map(|cid| cid == trimmed_field)
                    })
                    .unwrap_or(false)
            }
        })
        .and_then(|f| f.para_idx)
        .and_then(|p_idx| idx.paragraphs.get(p_idx))
        .map(|p| extract_para_style_template(p.span.slice(&doc_xml)).run_style)
        .unwrap_or_default();

    let res = mutate_zotero_citation_items_with_opts(
        &doc_xml,
        field,
        &append_items,
        remove_keys,
        &update_specs,
        &run_style,
        allow_delete,
    )
    .map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &res.updated_doc_xml);
    Ok(res)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_cite_edit_in_library_with_opts(
    input: &Path,
    output: Option<&Path>,
    field: &str,
    append_keys: &[String],
    remove_keys: &[String],
    locator: Option<&str>,
    label: Option<&str>,
    prefix: Option<&str>,
    suffix: Option<&str>,
    suppress_author: bool,
    item_specs_json: Option<&str>,
    update_attrs_json: Option<&str>,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    library: Option<&str>,
    allow_delete: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_cite_edit_with_specs_in_library_with_opts(
        &mut pkg,
        field,
        append_keys,
        remove_keys,
        locator,
        label,
        prefix,
        suffix,
        suppress_author,
        item_specs_json,
        update_attrs_json,
        explicit_db,
        config_override,
        bib_file,
        library,
        allow_delete,
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());

    let rep = CiteEditReport {
        field_index: res.field_index,
        citation_id: res.citation_id,
        item_keys: res.item_keys,
        display_text: res.display_text,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };

    if json_out {
        emit_write_json_with_hashes(&rep, &hashes)?;
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Updated Zotero field #{} (keys={:?}, display='{}'){}",
            rep.field_index,
            rep.item_keys
                .iter()
                .map(|k| escape_terminal_text(k))
                .collect::<Vec<_>>(),
            escape_terminal_text(&rep.display_text),
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {}", escape_terminal_text(d)))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct CiteRemoveCliReport {
    pub report: CiteRemoveReport,
    pub dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn apply_cite_remove(
    pkg: &mut DocxPackage,
    fields: &[String],
    keys: &[String],
    track: bool,
    author: Option<&str>,
    sync_previews: bool,
    style_mode: Option<&str>,
    trim_whitespace: bool,
) -> Result<CiteRemoveReport, String> {
    let parsed_style = match style_mode.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(parse_preview_cite_style(raw)?),
        None => None,
    };
    let mut part_pairs = Vec::new();
    for fixed in [
        "word/document.xml",
        "word/footnotes.xml",
        "word/endnotes.xml",
        "word/styles.xml",
    ] {
        if pkg.has_part(fixed) {
            let xml = pkg.read_part_string(fixed).map_err(|e| e.to_string())?;
            part_pairs.push((fixed.to_string(), xml));
        }
    }
    let parts_ref: Vec<(&str, &str)> = part_pairs
        .iter()
        .map(|(n, x)| (n.as_str(), x.as_str()))
        .collect();
    let opts = CiteRemoveOptions {
        field_ids: fields.to_vec(),
        keys: keys.to_vec(),
        track,
        author: author.map(str::to_string),
        sync_previews,
        style_mode: parsed_style,
        trim_whitespace,
    };
    let (updated_parts, rep) =
        remove_zotero_citation_fields(&parts_ref, &opts).map_err(|e| e.to_string())?;
    for (part_name, updated_xml) in updated_parts {
        pkg.set_part_string(&part_name, &updated_xml);
    }
    Ok(rep)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_cite_remove(
    input: &Path,
    output: Option<&Path>,
    fields: &[String],
    keys: &[String],
    track: bool,
    author: &str,
    no_sync_previews: bool,
    no_trim_whitespace: bool,
    style_mode: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_cite_remove(
        &mut pkg,
        fields,
        keys,
        track,
        Some(author),
        !no_sync_previews,
        style_mode,
        !no_trim_whitespace,
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, track, commit)?;
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let cli_rep = CiteRemoveCliReport {
        report: rep,
        dry_run,
        destination: save_rep.map(|r| redact_home_path(&r.destination.display().to_string())),
    };

    if json_out {
        emit_write_json_with_hashes(&cli_rep, &hashes)?;
    } else {
        let prefix = if cli_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Removed {} field(s), shrunk {} field(s), previews_updated={}, tracked_deletions={}{}",
            cli_rep.report.fields_removed,
            cli_rep.report.fields_shrunk,
            cli_rep.report.previews_updated,
            cli_rep.report.tracked_deletions,
            cli_rep
                .destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
        for f in &cli_rep.report.fields {
            println!(
                "  {} field #{} ({}): '{}' -> '{}' (removed={:?})",
                f.part,
                f.field_index,
                f.citation_id.as_deref().unwrap_or("-"),
                f.display_before,
                f.display_after,
                f.removed_keys
            );
        }
        for w in &cli_rep.report.warnings {
            println!("  [WARNING] {w}");
        }
    }
    Ok(())
}

pub fn parse_preview_cite_style(raw: &str) -> Result<PreviewCiteStyle, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "nature" | "nature-numeric" | "nature_numeric" | "numeric" => {
            Ok(PreviewCiteStyle::NatureNumeric)
        }
        "author-year" | "author_year" | "authoryear" => Ok(PreviewCiteStyle::AuthorYear),
        "gbt7714" | "gbt7714-numeric" | "gbt7714_numeric" | "gb/t7714" => {
            Ok(PreviewCiteStyle::Gbt7714Numeric)
        }
        "gbt7714-author-year" | "gbt7714_author_year" | "gbt7714-ay" => {
            Ok(PreviewCiteStyle::Gbt7714AuthorYear)
        }
        "ieee" | "ieee-numeric" | "ieee_numeric" => Ok(PreviewCiteStyle::IeeeNumeric),
        "apa7" | "apa-7" | "apa_7" | "apa" => Ok(PreviewCiteStyle::Apa7),
        other => Err(format!(
            "unknown citation preview style '{other}' (expected nature|author-year|gbt7714-numeric|gbt7714-author-year|ieee|apa7)"
        )),
    }
}

fn collect_sync_preview_parts(
    pkg: &DocxPackage,
    with_bib: bool,
) -> Result<Vec<(String, String)>, String> {
    let mut part_pairs = Vec::new();
    for fixed in [
        "word/document.xml",
        "word/footnotes.xml",
        "word/endnotes.xml",
    ] {
        if pkg.has_part(fixed) {
            let xml = pkg.read_part_string(fixed).map_err(|e| e.to_string())?;
            part_pairs.push((fixed.to_string(), xml));
        }
    }
    if with_bib && pkg.has_part("word/styles.xml") {
        let styles_xml = pkg
            .read_part_string("word/styles.xml")
            .map_err(|e| e.to_string())?;
        part_pairs.push(("word/styles.xml".to_string(), styles_xml));
    }
    Ok(part_pairs)
}

pub fn resolve_compiled_csl_style(
    csl_ref: &str,
    styles_dir: Option<&Path>,
) -> Result<CompiledCslStyle, String> {
    let raw = csl_ref.trim();
    if raw.is_empty() {
        return Err("empty CSL style reference".to_string());
    }
    let direct = expand_tilde(Path::new(raw));
    if direct.is_file() {
        return CompiledCslStyle::from_file(&direct, styles_dir).map_err(|e| e.to_string());
    }
    let resolved = resolve_journal_style(raw, styles_dir).map_err(|e| e.to_string())?;
    if let Some(ref inst) = resolved.installed_path {
        let p = expand_tilde(Path::new(inst));
        if p.is_file() {
            return CompiledCslStyle::from_file(&p, styles_dir).map_err(|e| e.to_string());
        }
    }
    Err(format!(
        "CSL style '{raw}' has no local .csl file installed (pass a path to a .csl file or install it into --styles-dir)"
    ))
}

pub fn apply_cite_sync_preview_with_options(
    pkg: &mut DocxPackage,
    style_mode: PreviewCiteStyle,
    opts: SyncPreviewOptions,
) -> Result<SyncPreviewReport, String> {
    let part_pairs = collect_sync_preview_parts(pkg, opts.with_bib)?;
    let parts_ref: Vec<(&str, &str)> = part_pairs
        .iter()
        .map(|(n, x)| (n.as_str(), x.as_str()))
        .collect();
    let (updated_parts, rep) =
        sync_zotero_citation_previews_in_parts_with_options(&parts_ref, style_mode, opts)
            .map_err(|e| e.to_string())?;
    for (part_name, updated_xml) in updated_parts {
        pkg.set_part_string(&part_name, &updated_xml);
    }
    Ok(rep)
}

pub fn apply_cite_sync_preview_with_compiled_csl(
    pkg: &mut DocxPackage,
    csl_style: &CompiledCslStyle,
    opts: SyncPreviewOptions,
) -> Result<SyncPreviewReport, String> {
    let part_pairs = collect_sync_preview_parts(pkg, opts.with_bib)?;
    let parts_ref: Vec<(&str, &str)> = part_pairs
        .iter()
        .map(|(n, x)| (n.as_str(), x.as_str()))
        .collect();
    let (updated_parts, rep) =
        sync_zotero_citation_previews_in_parts_with_csl(&parts_ref, csl_style, opts)
            .map_err(|e| e.to_string())?;
    for (part_name, updated_xml) in updated_parts {
        pkg.set_part_string(&part_name, &updated_xml);
    }
    Ok(rep)
}

pub fn apply_cite_sync_preview_with_csl(
    pkg: &mut DocxPackage,
    style_mode: PreviewCiteStyle,
    csl_ref: Option<&str>,
    styles_dir: Option<&Path>,
    opts: SyncPreviewOptions,
) -> Result<SyncPreviewReport, String> {
    if let Some(raw) = csl_ref.map(str::trim).filter(|s| !s.is_empty()) {
        let compiled = resolve_compiled_csl_style(raw, styles_dir)?;
        apply_cite_sync_preview_with_compiled_csl(pkg, &compiled, opts)
    } else {
        apply_cite_sync_preview_with_options(pkg, style_mode, opts)
    }
}

pub fn parse_author_case(raw: &str) -> Result<AuthorCase, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "upper" | "uppercase" | "all-caps" | "all_caps" => Ok(AuthorCase::Upper),
        "title" | "titlecase" | "title-case" | "title_case" => Ok(AuthorCase::Title),
        other => Err(format!(
            "unknown author case '{other}' (expected upper|title)"
        )),
    }
}

pub fn apply_cite_sync_preview_with_opts(
    pkg: &mut DocxPackage,
    style_mode: PreviewCiteStyle,
    with_bib: bool,
) -> Result<SyncPreviewReport, String> {
    apply_cite_sync_preview_with_options(
        pkg,
        style_mode,
        SyncPreviewOptions {
            with_bib,
            bilingual: false,
            author_case: AuthorCase::Upper,
        },
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn cmd_cite_sync_preview(
    input: &Path,
    output: Option<&Path>,
    style_mode_raw: &str,
    with_bib: bool,
    bilingual: bool,
    author_case_raw: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    cmd_cite_sync_preview_with_csl(
        input,
        output,
        style_mode_raw,
        None,
        None,
        with_bib,
        bilingual,
        author_case_raw,
        commit,
        json_out,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_cite_sync_preview_with_csl(
    input: &Path,
    output: Option<&Path>,
    style_mode_raw: &str,
    csl_ref: Option<&str>,
    styles_dir: Option<&Path>,
    with_bib: bool,
    bilingual: bool,
    author_case_raw: &str,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let style_mode = parse_preview_cite_style(style_mode_raw)?;
    let author_case = parse_author_case(author_case_raw)?;
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_cite_sync_preview_with_csl(
        &mut pkg,
        style_mode,
        csl_ref,
        styles_dir,
        SyncPreviewOptions {
            with_bib,
            bilingual,
            author_case,
        },
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if dry_run { "[DRY-RUN]" } else { "[OK]" };
        let bib_note = if rep.bib_entries_updated > 0 {
            format!(", bib_entries={}", rep.bib_entries_updated)
        } else {
            String::new()
        };
        let engine_note = rep
            .engine
            .as_deref()
            .map(|e| format!(", engine={e}"))
            .unwrap_or_default();
        println!(
            "{prefix} Synced {} of {} Zotero citation preview(s) ({} unique reference(s), mode={:?}{engine_note}{bib_note}){}",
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
            println!(
                "  field #{}: '{}' -> '{}'",
                c.field_index,
                escape_terminal_text(&c.before),
                escape_terminal_text(&c.after)
            );
        }
        for w in &rep.warnings {
            println!("  [WARNING] {w}");
        }
    }
    Ok(())
}

pub fn parse_csl_json_items_str(raw: &str) -> Result<Vec<serde_json::Value>, String> {
    let clean = raw.trim_start_matches('\u{FEFF}').trim();
    if clean.is_empty() {
        return Err("CSL-JSON input is empty".to_string());
    }
    let val: serde_json::Value =
        serde_json::from_str(clean).map_err(|e| format!("invalid CSL-JSON: {e}"))?;
    match val {
        serde_json::Value::Array(items) => Ok(items),
        serde_json::Value::Object(mut map) => match map.remove("items") {
            Some(serde_json::Value::Array(items)) => Ok(items),
            _ => Err(
                "expected CSL-JSON top-level array `[...]` or object `{\"items\": [...]}`"
                    .to_string(),
            ),
        },
        _ => Err(
            "expected CSL-JSON top-level array `[...]` or object `{\"items\": [...]}`".to_string(),
        ),
    }
}

pub fn read_csl_json_items_file(path: &Path) -> Result<Vec<serde_json::Value>, String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("failed to read CSL-JSON '{}': {e}", path.display()))?;
    let text = decode_xml_bytes_to_string(&path.display().to_string(), bytes)
        .map_err(|e| format!("failed to decode CSL-JSON '{}': {e}", path.display()))?;
    parse_csl_json_items_str(&text)
}

pub fn apply_cite_sync_itemdata(
    pkg: &mut DocxPackage,
    csl_json_items: &[serde_json::Value],
    opts: &SyncItemDataOptions,
) -> Result<SyncItemDataReport, String> {
    let mut part_pairs = Vec::new();
    for fixed in [
        "word/document.xml",
        "word/footnotes.xml",
        "word/endnotes.xml",
    ] {
        if pkg.has_part(fixed) {
            let xml = pkg.read_part_string(fixed).map_err(|e| e.to_string())?;
            part_pairs.push((fixed.to_string(), xml));
        }
    }
    let parts_ref: Vec<(&str, &str)> = part_pairs
        .iter()
        .map(|(n, x)| (n.as_str(), x.as_str()))
        .collect();
    let (updated_parts, rep) = sync_zotero_itemdata_in_parts(&parts_ref, csl_json_items, opts)
        .map_err(|e| e.to_string())?;
    if !opts.dry_run {
        for (part_name, updated_xml) in updated_parts {
            pkg.set_part_string(&part_name, &updated_xml);
        }
    }
    Ok(rep)
}

#[derive(Debug, Serialize)]
pub struct CiteSyncItemDataCliReport {
    #[serde(flatten)]
    pub report: SyncItemDataReport,
    pub destination: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_cite_sync_itemdata(
    input: &Path,
    output: Option<&Path>,
    from_json: Option<&Path>,
    detach_stale_uris: bool,
    detach_uris: Vec<String>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let clean_detach_uris: Vec<String> = detach_uris
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if from_json.is_none() && !detach_stale_uris && clean_detach_uris.is_empty() {
        return Err(
            "specify --from-json <PATH> and/or --detach-stale-uris / --detach-uris".to_string(),
        );
    }
    let csl_items = match from_json {
        Some(p) => read_csl_json_items_file(p)?,
        None => Vec::new(),
    };
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let has_if_match = commit.expected_sha256.is_some();
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let opts = SyncItemDataOptions {
        dry_run,
        detach_stale_uris,
        detach_uris: clean_detach_uris,
    };
    let rep = apply_cite_sync_itemdata(&mut pkg, &csl_items, &opts)?;
    let changed = rep.fields_updated > 0 || rep.items_updated > 0 || rep.uris_detached > 0;
    let save_rep = if changed || output.is_some() || has_if_match {
        if dry_run && commit.diff && changed {
            let mut staged_pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
            let staged_opts = SyncItemDataOptions {
                dry_run: false,
                ..opts.clone()
            };
            let _ = apply_cite_sync_itemdata(&mut staged_pkg, &csl_items, &staged_opts)?;
            commit_package(&mut staged_pkg, input, dest, false, commit)?
        } else {
            commit_package(&mut pkg, input, dest, false, commit)?
        }
    } else {
        None
    };

    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let cli_rep = CiteSyncItemDataCliReport {
        report: rep,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };
    if json_out {
        emit_write_json_with_hashes(&cli_rep, &hashes)?;
    } else {
        let prefix = if dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Synced embedded Zotero itemData (fields_scanned={}, fields_updated={}, items_updated={}, uris_detached={}){}",
            cli_rep.report.fields_scanned,
            cli_rep.report.fields_updated,
            cli_rep.report.items_updated,
            cli_rep.report.uris_detached,
            cli_rep
                .destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct CitePrefsGetReport {
    pub found: bool,
    pub prefs: Option<ZoteroPrefs>,
    pub custom_xml_metadata: Vec<CustomXmlCiteMetadata>,
}

#[derive(Debug, Serialize)]
pub struct CitePrefsSetReport {
    pub prefs: ZoteroPrefs,
    pub changed: bool,
    pub custom_props_created: bool,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn apply_cite_prefs_get(pkg: &DocxPackage) -> Result<CitePrefsGetReport, String> {
    let custom_xml = if pkg.has_part("docProps/custom.xml") {
        Some(
            pkg.read_part_string("docProps/custom.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let prefs = read_zotero_prefs(custom_xml.as_deref()).map_err(|e| e.to_string())?;

    let mut custom_xml_parts: Vec<(String, String)> = Vec::new();
    for part_name in pkg.part_names() {
        if part_name.starts_with("customXml/item")
            && part_name.ends_with(".xml")
            && let Ok(content) = pkg.read_part_string(&part_name)
        {
            custom_xml_parts.push((part_name, content));
        }
    }
    let part_refs: Vec<(&str, &str)> = custom_xml_parts
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_str()))
        .collect();
    let custom_xml_metadata = inspect_custom_xml_zotero_metadata(&part_refs);

    Ok(CitePrefsGetReport {
        found: prefs.is_some(),
        prefs,
        custom_xml_metadata,
    })
}

pub fn cmd_cite_prefs_get(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let rep = apply_cite_prefs_get(&pkg)?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else if let Some(ref p) = rep.prefs {
        println!("Zotero Preferences (chunks={}):", p.chunk_count);
        println!(
            "  Style                   : {}",
            escape_terminal_text(p.style_id.as_deref().unwrap_or("(unset)"))
        );
        println!(
            "  Locale                  : {}",
            escape_terminal_text(p.locale.as_deref().unwrap_or("(unset)"))
        );
        println!("  Has Bibliography        : {:?}", p.has_bibliography);
        println!("  Field Type              : {:?}", p.field_type);
        println!("  Note Type               : {:?}", p.note_type);
        println!("  Delay Citation Updates  : {:?}", p.delay_citation_updates);
        println!(
            "  Auto Journal Abbrev     : {:?}",
            p.automatic_journal_abbreviations
        );
        println!("  Store References        : {:?}", p.store_references);
        if !rep.custom_xml_metadata.is_empty() {
            println!(
                "  customXml parts         : {}",
                rep.custom_xml_metadata.len()
            );
        }
    } else {
        println!("No ZOTERO_PREF_* entries found in docProps/custom.xml.");
        if !rep.custom_xml_metadata.is_empty() {
            println!(
                "Found {} customXml/item*.xml part(s).",
                rep.custom_xml_metadata.len()
            );
        }
    }
    Ok(())
}

pub fn apply_cite_prefs_set(
    pkg: &mut DocxPackage,
    patch: &ZoteroPrefsPatch,
) -> Result<(ZoteroPrefs, bool, bool), String> {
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
    let (updated_custom, prefs, changed) =
        write_zotero_prefs(existing_custom.as_deref(), patch, &sess).map_err(|e| e.to_string())?;

    if changed {
        pkg.set_part_string("docProps/custom.xml", &updated_custom);
        if !had_custom {
            if pkg.has_part("_rels/.rels") {
                let rels = pkg
                    .read_part_string("_rels/.rels")
                    .map_err(|e| e.to_string())?;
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

    Ok((prefs, changed, !had_custom && changed))
}

pub fn cmd_cite_prefs_set(
    input: &Path,
    output: Option<&Path>,
    patch: &ZoteroPrefsPatch,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let (prefs, changed, custom_props_created) = apply_cite_prefs_set(&mut pkg, patch)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());

    let rep = CitePrefsSetReport {
        prefs,
        changed,
        custom_props_created,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };

    if json_out {
        emit_write_json_with_hashes(&rep, &hashes)?;
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Updated Zotero prefs (changed={}, chunks={}, style={:?}, locale={:?}){}",
            rep.changed,
            rep.prefs.chunk_count,
            rep.prefs.style_id,
            rep.prefs.locale,
            rep.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn collect_citation_audit_parts(pkg: &DocxPackage) -> Result<Vec<(String, String)>, String> {
    Ok(collect_citation_audit_parts_with_predecoded(pkg, None)?
        .into_iter()
        .map(|(name, xml)| (name, xml.into_owned()))
        .collect())
}

pub fn collect_citation_audit_parts_with_predecoded<'a>(
    pkg: &DocxPackage,
    predecoded_doc_xml: Option<&'a str>,
) -> Result<Vec<(String, Cow<'a, str>)>, String> {
    let mut part_names = Vec::new();
    for fixed in [
        "word/document.xml",
        "word/footnotes.xml",
        "word/endnotes.xml",
    ] {
        if pkg.has_part(fixed) {
            part_names.push(fixed.to_string());
        }
    }
    let mut extras: Vec<String> = pkg
        .part_names()
        .into_iter()
        .filter(|n| {
            (n.starts_with("word/header") || n.starts_with("word/footer"))
                && n.ends_with(".xml")
                && !n.contains("_rels")
        })
        .collect();
    extras.sort();
    extras.dedup();
    part_names.extend(extras);

    let mut out = Vec::with_capacity(part_names.len());
    for name in part_names {
        if name == "word/document.xml"
            && let Some(doc_xml) = predecoded_doc_xml
        {
            out.push((name, Cow::Borrowed(doc_xml)));
            continue;
        }
        let xml = pkg.read_part_string(&name).map_err(|e| e.to_string())?;
        out.push((name, Cow::Owned(xml)));
    }
    Ok(out)
}

#[cfg(test)]
pub fn apply_cite_audit(
    pkg: &DocxPackage,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    collection: Option<&str>,
) -> Result<CiteAuditReport, String> {
    apply_cite_audit_in_library(
        pkg,
        explicit_db,
        config_override,
        bib_file,
        collection,
        None,
    )
}

#[cfg(test)]
pub fn apply_cite_audit_in_library(
    pkg: &DocxPackage,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    collection: Option<&str>,
    library: Option<&str>,
) -> Result<CiteAuditReport, String> {
    let (rep, _) = apply_cite_audit_in_library_with_wal(
        pkg,
        explicit_db,
        config_override,
        bib_file,
        collection,
        library,
    )?;
    Ok(rep)
}

#[cfg(test)]
pub fn apply_cite_audit_in_library_with_wal(
    pkg: &DocxPackage,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    collection: Option<&str>,
    library: Option<&str>,
) -> Result<(CiteAuditReport, bool), String> {
    apply_cite_audit_in_library_with_wal_and_options(
        pkg,
        explicit_db,
        config_override,
        bib_file,
        collection,
        library,
        CitationAuditOptions::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn apply_cite_audit_in_library_with_wal_and_options(
    pkg: &DocxPackage,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    collection: Option<&str>,
    library: Option<&str>,
    options: CitationAuditOptions,
) -> Result<(CiteAuditReport, bool), String> {
    apply_cite_audit_in_library_with_predecoded(
        pkg,
        None,
        explicit_db,
        config_override,
        bib_file,
        collection,
        library,
        options,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn apply_cite_audit_in_library_with_predecoded(
    pkg: &DocxPackage,
    predecoded_doc_xml: Option<&str>,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    collection: Option<&str>,
    library: Option<&str>,
    options: CitationAuditOptions,
) -> Result<(CiteAuditReport, bool), String> {
    let clean_library = library.map(str::trim).filter(|s| !s.is_empty());
    if bib_file.is_some() && explicit_db.is_some() {
        return Err("specify either --db or --bib, not both".to_string());
    }
    if bib_file.is_some() && (collection.is_some() || clean_library.is_some()) {
        return Err(
            "--collection and --library/--group can only be used with a Zotero SQLite database (not --bib)"
                .to_string(),
        );
    }

    let part_pairs = collect_citation_audit_parts_with_predecoded(pkg, predecoded_doc_xml)?;
    let parts_ref: Vec<(&str, &str)> = part_pairs
        .iter()
        .map(|(name, xml)| (name.as_str(), xml.as_ref()))
        .collect();

    let custom_xml = if pkg.has_part("docProps/custom.xml") {
        Some(
            pkg.read_part_string("docProps/custom.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let mut wal_warning = false;
    let (library_entries, uncited_scope_entries) = if let Some(bib_path) = bib_file {
        let backend = BibFileBackend::open(bib_path).map_err(|e| e.to_string())?;
        let entries = backend.entries().to_vec();
        (Some(entries.clone()), Some(entries))
    } else if explicit_db.is_some()
        || collection.is_some()
        || clean_library.is_some()
        || options.check_db_uri_drift
    {
        let backend = ZoteroSqliteBackend::discover_and_open(explicit_db, config_override)
            .map_err(|e| e.to_string())?;
        wal_warning = backend.wal_uncheckpointed_warning();
        let matched_entries = if let Some(lib) = clean_library {
            backend
                .all_citable_entries_in_library(Some(lib))
                .map_err(|e| e.to_string())?
        } else {
            let (keys, dois) =
                collect_cited_keys_and_dois(&parts_ref).map_err(|e| e.to_string())?;
            backend
                .lookup_entries_by_keys_and_dois(&keys, &dois)
                .map_err(|e| e.to_string())?
        };
        let col_entries = match collection {
            Some(col) => Some(
                backend
                    .collection_entries_with_library(col, clean_library)
                    .map_err(|e| e.to_string())?,
            ),
            None => None,
        };
        (Some(matched_entries), col_entries)
    } else {
        (None, None)
    };

    let rep = audit_citations_in_parts_with_options(
        &parts_ref,
        custom_xml.as_deref(),
        library_entries.as_deref(),
        uncited_scope_entries.as_deref(),
        options,
    )
    .map_err(|e| e.to_string())?;
    Ok((rep, wal_warning))
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_cite_audit_in_library_with_options(
    path: &Path,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    collection: Option<&str>,
    library: Option<&str>,
    options: CitationAuditOptions,
    json_out: bool,
) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let (rep, wal_warning) = apply_cite_audit_in_library_with_wal_and_options(
        &pkg,
        explicit_db,
        config_override,
        bib_file,
        collection,
        library,
        options,
    )?;

    if json_out {
        if wal_warning {
            let mut val = serde_json::to_value(&rep).map_err(|e| e.to_string())?;
            if let Some(obj) = val.as_object_mut() {
                obj.insert(
                    "warnings".to_string(),
                    serde_json::json!([ZOTERO_WAL_UNCHECKPOINTED_WARNING]),
                );
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&val).map_err(|e| e.to_string())?
            );
        } else {
            println!(
                "{}",
                serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
            );
        }
        return Ok(());
    }

    if wal_warning {
        eprintln!("[WARNING] {ZOTERO_WAL_UNCHECKPOINTED_WARNING}");
    }

    let status = if rep.is_clean { "[OK]" } else { "[WARN]" };
    println!(
        "{status} Citation audit scanned {} part(s): {} citation(s), {} bibliography(ies), {} unique cited item(s), {} issue(s).",
        rep.parts_scanned.len(),
        rep.total_citations,
        rep.total_bibliographies,
        rep.unique_cited_items,
        rep.issue_count
    );
    if rep.prefs_present {
        println!(
            "  Zotero Prefs: present (style={})",
            escape_terminal_text(rep.style_id.as_deref().unwrap_or("(unset)"))
        );
    }
    if rep.library_checked {
        println!(
            "  Library     : checked {} entry(ies){}",
            rep.library_entry_count,
            if rep.uncited_checked {
                format!(", uncited scope={} entry(ies)", rep.uncited_scope_count)
            } else {
                String::new()
            }
        );
    }

    if !rep.orphan_fld_chars.is_empty() {
        println!("  Orphan <w:fldChar> ({}):", rep.orphan_fld_chars.len());
        for o in &rep.orphan_fld_chars {
            let loc = o
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            println!(
                "    - {} ({loc}, byte {}): {}",
                escape_terminal_text(&o.part),
                o.byte_offset,
                o.kind
            );
        }
    }
    if !rep.field_errors.is_empty() {
        println!("  Field/Payload Errors ({}):", rep.field_errors.len());
        for e in &rep.field_errors {
            let loc = e
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            println!(
                "    - {} ({loc}, field {} {:?}): {} | {}",
                escape_terminal_text(&e.part),
                e.field_index,
                e.kind,
                escape_terminal_text(&e.message),
                escape_terminal_text(&e.snippet)
            );
        }
    }
    if !rep.duplicate_citation_ids.is_empty() {
        println!(
            "  Duplicate Zotero citationIDs ({}):",
            rep.duplicate_citation_ids.len()
        );
        for d in &rep.duplicate_citation_ids {
            let locs: Vec<String> = d
                .locations
                .iter()
                .map(|l| {
                    let p = l
                        .para_idx
                        .map(|idx| format!("p{idx}"))
                        .unwrap_or_else(|| "?".to_string());
                    format!("{}:{p}", escape_terminal_text(&l.part))
                })
                .collect();
            println!(
                "    - '{}' ({}x): {}",
                escape_terminal_text(&d.citation_id),
                d.count,
                locs.join(", ")
            );
        }
    }
    if !rep.duplicate_bibliography_works.is_empty() {
        println!(
            "  Duplicate Bibliography Works ({}):",
            rep.duplicate_bibliography_works.len()
        );
        for d in &rep.duplicate_bibliography_works {
            println!(
                "    - [{}] {} -> keys=[{}] fields=[{}] titles=[{}]",
                escape_terminal_text(&d.canonical_reason),
                escape_terminal_text(&d.normalized_match),
                escape_terminal_text(&d.item_keys.join(", ")),
                escape_terminal_text(&d.field_ids.join(", ")),
                escape_terminal_text(&d.titles.join(" | ")),
            );
        }
    }
    if !rep.track_changes_hazards.is_empty() {
        println!(
            "  Track Changes Hazards ({}):",
            rep.track_changes_hazards.len()
        );
        for h in &rep.track_changes_hazards {
            let loc = h
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            println!(
                "    - {} ({loc}, manager={}): {} | {}",
                escape_terminal_text(&h.part),
                h.manager,
                escape_terminal_text(&h.reason),
                escape_terminal_text(&h.snippet)
            );
        }
    }
    if !rep.preference_issues.is_empty() {
        println!(
            "  Zotero Preference Issues ({}):",
            rep.preference_issues.len()
        );
        for p in &rep.preference_issues {
            println!("    - [{}] {}", p.kind, escape_terminal_text(&p.message));
        }
    }
    if !rep.missing_items.is_empty() {
        println!("  Missing Cited Items ({}):", rep.missing_items.len());
        for m in &rep.missing_items {
            println!(
                "    - [{}] {} ({} citation site(s))",
                escape_terminal_text(&m.key),
                escape_terminal_text(m.title.as_deref().unwrap_or(&m.uri)),
                m.locations.len()
            );
        }
    }
    if !rep.stale_items.is_empty() {
        println!("  Stale Cited Items ({}):", rep.stale_items.len());
        for s in &rep.stale_items {
            println!(
                "    - [{}] {}",
                escape_terminal_text(&s.key),
                escape_terminal_text(&s.reasons.join("; "))
            );
        }
    }
    if !rep.uncited_items.is_empty() {
        println!("  Uncited Reference Items ({}):", rep.uncited_items.len());
        for u in &rep.uncited_items {
            println!(
                "    - [{}] {} ({}) - {}",
                escape_terminal_text(&u.key),
                escape_terminal_text(&u.first_author),
                escape_terminal_text(&u.year),
                escape_terminal_text(&u.title)
            );
        }
    }
    if !rep.naked_superscripts.is_empty() {
        println!(
            "  Naked Superscript Citations / Placeholders ({}):",
            rep.naked_superscripts.len()
        );
        for n in &rep.naked_superscripts {
            let loc = n
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            println!(
                "    - {} ({loc}) '{}': {} | {}",
                escape_terminal_text(&n.part),
                escape_terminal_text(&n.text),
                escape_terminal_text(&n.reason),
                escape_terminal_text(&n.snippet)
            );
        }
    }
    if !rep.cjk_unsplit_creators.is_empty() {
        println!(
            "  Unsplit CJK Creators ({}):",
            rep.cjk_unsplit_creators.len()
        );
        for c in &rep.cjk_unsplit_creators {
            println!(
                "    - [{}] {}='{}' ({}): {}",
                escape_terminal_text(&c.item_key),
                escape_terminal_text(&c.role),
                escape_terminal_text(&c.family),
                escape_terminal_text(&c.source),
                escape_terminal_text(&c.reason)
            );
        }
    }
    if !rep.placeholder_pdf_titles.is_empty() {
        println!(
            "  Placeholder PDF Titles ({}):",
            rep.placeholder_pdf_titles.len()
        );
        for p in &rep.placeholder_pdf_titles {
            println!(
                "    - [{}] '{}' ({}): {}",
                escape_terminal_text(&p.item_key),
                escape_terminal_text(&p.title),
                escape_terminal_text(&p.source),
                escape_terminal_text(&p.reason)
            );
        }
    }
    if rep.modified_lock_count > 0 {
        println!("  Modified Lock Citations: {}", rep.modified_lock_count);
    }
    if !rep.findings.is_empty() {
        println!("  Audit Findings ({}):", rep.findings.len());
        for f in &rep.findings {
            let loc = f
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            let field_note = f
                .field_index
                .map(|idx| format!(", field {idx}"))
                .unwrap_or_default();
            let key_note = f
                .item_key
                .as_deref()
                .map(|k| format!(" [{}]", escape_terminal_text(k)))
                .unwrap_or_default();
            let diff_note = match (f.current_value.as_deref(), f.suggested_value.as_deref()) {
                (Some(cur), Some(sug)) => format!(
                    " ({} -> {})",
                    escape_terminal_text(cur),
                    escape_terminal_text(sug)
                ),
                (Some(cur), None) => format!(" (current={})", escape_terminal_text(cur)),
                (None, Some(sug)) => format!(" (suggested={})", escape_terminal_text(sug)),
                (None, None) => String::new(),
            };
            println!(
                "    - [{}] {} ({}{}):{} {}{}",
                escape_terminal_text(&f.code),
                escape_terminal_text(&f.part),
                loc,
                field_note,
                key_note,
                escape_terminal_text(&f.message),
                diff_note
            );
        }
    }

    Ok(())
}

#[derive(Debug, Serialize)]
pub struct CiteRepairCliReport {
    pub report: CiteRepairReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bib_style: Option<HardenBibliographyStyleReport>,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn apply_cite_repair_with_options(
    pkg: &mut DocxPackage,
    options: RepairOptions,
) -> Result<CiteRepairReport, String> {
    let part_pairs = collect_citation_audit_parts(pkg)?;
    let parts_ref: Vec<(&str, &str)> = part_pairs
        .iter()
        .map(|(name, xml)| (name.as_str(), xml.as_str()))
        .collect();
    let custom_xml = if pkg.has_part("docProps/custom.xml") {
        Some(
            pkg.read_part_string("docProps/custom.xml")
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let res = repair_citations_in_parts_with_options(&parts_ref, custom_xml.as_deref(), options)
        .map_err(|e| e.to_string())?;

    for (part_name, updated_xml) in &res.updated_parts {
        pkg.set_part_string(part_name, updated_xml);
    }

    if let Some(ref updated_custom) = res.updated_custom_xml {
        pkg.set_part_string("docProps/custom.xml", updated_custom);
        if res.custom_xml_created {
            if pkg.has_part("_rels/.rels") {
                let rels = pkg
                    .read_part_string("_rels/.rels")
                    .map_err(|e| e.to_string())?;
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

    Ok(res.report)
}

pub fn cmd_cite_repair_with_options(
    input: &Path,
    output: Option<&Path>,
    options: RepairOptions,
    harden_bib_style: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let has_if_match = commit.expected_sha256.is_some();
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let report = apply_cite_repair_with_options(&mut pkg, options)?;
    let mut bib_full = if harden_bib_style {
        let mut f = apply_format_bib_style_full(
            &mut pkg,
            &FormatBibStyleOptions {
                dry_run: false,
                ..Default::default()
            },
        )?;
        f.styles.dry_run = dry_run;
        Some(f)
    } else {
        None
    };
    let bib_changes = bib_full.as_ref().map(|b| b.total_changes()).unwrap_or(0);
    let bib_style = bib_full.take().map(|b| b.styles);
    let save_rep =
        if report.repairs_applied > 0 || bib_changes > 0 || output.is_some() || has_if_match {
            commit_package(&mut pkg, input, dest, false, commit)?
        } else {
            None
        };

    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let cli_rep = CiteRepairCliReport {
        report,
        bib_style,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };

    if json_out {
        emit_write_json_with_hashes(&cli_rep, &hashes)?;
    } else {
        let prefix = if cli_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let r = &cli_rep.report;
        println!(
            "{prefix} Citation repair scanned {} part(s), applied {} repair(s) (rtf_escapes={}, reassigned_ids={}, display_runs={}, endnote={}, unwrapped_track={}, unrecoverable_track={}, modified_locks={}, prefs_repaired={}){}",
            r.parts_scanned.len(),
            r.repairs_applied,
            r.rtf_escapes_repaired.len(),
            r.citation_ids_reassigned.len(),
            r.display_runs_normalized.len(),
            r.endnote_fields_repaired.len(),
            r.unwrapped_track_hazards.len(),
            r.unrecoverable_track_hazards.len(),
            r.modified_lock_count,
            r.prefs_repaired.is_some(),
            cli_rep
                .destination
                .as_deref()
                .map(|d| format!(" -> {}", escape_terminal_text(d)))
                .unwrap_or_default()
        );
        for u in &r.unrecoverable_track_hazards {
            let loc = u
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            println!(
                "  [UNRECOVERABLE_TRACK] {} ({loc}, field {}): {} | {}",
                escape_terminal_text(&u.part),
                u.field_index,
                escape_terminal_text(&u.reason),
                escape_terminal_text(&u.snippet)
            );
        }
        for m in &r.modified_lock_citations {
            let loc = m
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            println!(
                "  [ZOTERO_MODIFIED_LOCK] {} ({loc}, field {}): {} (display='{}', cached={:?})",
                escape_terminal_text(&m.part),
                m.field_index,
                escape_terminal_text(&m.reason),
                escape_terminal_text(&m.display_text),
                m.cached_text.as_deref().map(escape_terminal_text)
            );
        }
        if let Some(ref b) = cli_rep.bib_style {
            println!(
                "  Bibliography styles: updated={}, created={}, unchanged={}",
                b.styles_updated,
                b.styles_created,
                b.unchanged_styles.len()
            );
        }
        for w in &r.warnings {
            println!("  [WARNING] {}", escape_terminal_text(w));
        }
    }
    Ok(())
}

pub fn resolve_bib_export_format(
    format_raw: Option<&str>,
    output: Option<&Path>,
) -> Result<BibExportFormat, String> {
    if let Some(raw) = format_raw {
        return parse_bib_export_format(raw).map_err(|e| e.to_string());
    }
    if let Some(out) = output
        && let Some(ext) = out.extension().and_then(|e| e.to_str())
    {
        match ext.to_ascii_lowercase().as_str() {
            "ris" => return Ok(BibExportFormat::Ris),
            "json" => return Ok(BibExportFormat::CslJson),
            "bib" => return Ok(BibExportFormat::Bibtex),
            _ => {}
        }
    }
    Ok(BibExportFormat::Bibtex)
}

pub fn apply_cite_export_bib(
    pkg: &DocxPackage,
    format: BibExportFormat,
) -> Result<ExportedBibReport, String> {
    let batch = pkg
        .read_parts_batch_strings(&[
            "word/document.xml",
            "word/footnotes.xml",
            "word/endnotes.xml",
        ])
        .map_err(|e| e.to_string())?;
    let mut parts_owned: Vec<(&str, &String)> = Vec::new();
    for fixed in [
        "word/document.xml",
        "word/footnotes.xml",
        "word/endnotes.xml",
    ] {
        if let Some(xml) = batch.get(fixed) {
            parts_owned.push((fixed, xml));
        }
    }
    let parts_ref: Vec<(&str, &str)> = parts_owned.iter().map(|(n, x)| (*n, x.as_str())).collect();
    export_embedded_citations_in_parts(&parts_ref, format).map_err(|e| e.to_string())
}

pub fn cmd_cite_export_bib(
    input: &Path,
    output: Option<&Path>,
    format_raw: Option<&str>,
    json_out: bool,
) -> Result<(), String> {
    let format = resolve_bib_export_format(format_raw, output)?;
    let pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_cite_export_bib(&pkg, format)?;
    if let Some(out_path) = output {
        if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(out_path, rep.content.as_bytes()).map_err(|e| e.to_string())?;
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else if let Some(out_path) = output {
        println!(
            "[OK] Exported {} unique reference(s) ({:?}, raw={}, duplicates_collapsed={}, zotero={}, endnote={}) -> {}",
            rep.unique_entries,
            rep.format,
            rep.raw_entries_found,
            rep.duplicates_collapsed,
            rep.zotero_entries,
            rep.endnote_entries,
            out_path.display()
        );
        for w in &rep.warnings {
            if w == ZOTERO_WAL_UNCHECKPOINTED_WARNING {
                eprintln!("[WARNING] {w}");
            } else {
                println!("  [WARNING] {w}");
            }
        }
    } else {
        crate::output::write_stdout_str(&rep.content)
            .map_err(|e| format!("stdout write error: {e}"))?;
        for w in &rep.warnings {
            eprintln!("[WARNING] {w}");
        }
    }
    Ok(())
}

fn ensure_pkg_zotero_prefs(pkg: &mut DocxPackage, style_id: Option<&str>) -> Result<bool, String> {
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
    let (custom_xml, changed) = ensure_zotero_prefs(existing_custom.as_deref(), style_id, &sess)
        .map_err(|e| e.to_string())?;
    if !changed {
        return Ok(false);
    }
    pkg.set_part_string("docProps/custom.xml", &custom_xml);
    if !had_custom {
        if pkg.has_part("_rels/.rels") {
            let rels = pkg
                .read_part_string("_rels/.rels")
                .map_err(|e| e.to_string())?;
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
    Ok(true)
}

fn load_word_sources_entries(pkg: &DocxPackage) -> Result<Vec<BibEntry>, String> {
    let names: Vec<String> = pkg
        .part_names()
        .into_iter()
        .filter(|n| n.starts_with("customXml/") && n.ends_with(".xml"))
        .collect();
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let batch = pkg
        .read_parts_batch_strings(&name_refs)
        .map_err(|e| e.to_string())?;
    let pairs: Vec<(&str, &str)> = batch
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let sources = scan_word_sources_in_parts(&pairs).map_err(|e| e.to_string())?;
    Ok(sources.iter().map(|s| s.to_bib_entry()).collect())
}

fn load_citation_library_for_upgrade_or_relink(
    pkg: &DocxPackage,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    library: Option<&str>,
) -> Result<Vec<BibEntry>, String> {
    let clean_library = library.map(str::trim).filter(|s| !s.is_empty());
    if let Some(bib_path) = bib_file {
        if explicit_db.is_some() {
            return Err("cannot combine --db with --bib".to_string());
        }
        if clean_library.is_some() {
            return Err(
                "--library/--group can only be used with a Zotero SQLite database (not --bib)"
                    .to_string(),
            );
        }
        Ok(BibFileBackend::open(bib_path)
            .map_err(|e| e.to_string())?
            .entries()
            .to_vec())
    } else if explicit_db.is_some() || clean_library.is_some() {
        ZoteroSqliteBackend::discover_and_open(explicit_db, config_override)
            .map_err(|e| e.to_string())?
            .all_citable_entries_in_library(clean_library)
            .map_err(|e| e.to_string())
    } else {
        let ws = load_word_sources_entries(pkg)?;
        let mut entries = match ZoteroSqliteBackend::discover_and_open(None, config_override) {
            Ok(db) => db.all_citable_entries().map_err(|e| e.to_string())?,
            Err(_) => Vec::new(),
        };
        for src in ws {
            let dup = entries.iter().any(|e| {
                e.year == src.year
                    && e.first_author.eq_ignore_ascii_case(&src.first_author)
                    && e.title.eq_ignore_ascii_case(&src.title)
            });
            if !dup {
                entries.push(src);
            }
        }
        if entries.is_empty() {
            return Err("no citation library found (specify --db or --bib)".to_string());
        }
        Ok(entries)
    }
}

pub fn apply_cite_upgrade_temp_in_library(
    pkg: &mut DocxPackage,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    library: Option<&str>,
    superscript: bool,
) -> Result<UpgradeTempReport, String> {
    let entries = load_citation_library_for_upgrade_or_relink(
        pkg,
        explicit_db,
        config_override,
        bib_file,
        library,
    )?;

    let batch = pkg
        .read_parts_batch_strings(&[
            "word/document.xml",
            "word/footnotes.xml",
            "word/endnotes.xml",
        ])
        .map_err(|e| e.to_string())?;
    let mut parts_owned: Vec<(&str, &String)> = Vec::new();
    for fixed in [
        "word/document.xml",
        "word/footnotes.xml",
        "word/endnotes.xml",
    ] {
        if let Some(xml) = batch.get(fixed) {
            parts_owned.push((fixed, xml));
        }
    }
    let parts_ref: Vec<(&str, &str)> = parts_owned.iter().map(|(n, x)| (*n, x.as_str())).collect();
    let (updated_parts, rep) = upgrade_temp_citations_in_parts(&parts_ref, &entries, superscript)
        .map_err(|e| e.to_string())?;
    for (part_name, updated_xml) in updated_parts {
        pkg.set_part_string(&part_name, &updated_xml);
    }
    if rep.markers_upgraded > 0 {
        let _ = ensure_pkg_zotero_prefs(pkg, None)?;
    }
    Ok(rep)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_cite_upgrade_temp_in_library(
    input: &Path,
    output: Option<&Path>,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    library: Option<&str>,
    superscript: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_cite_upgrade_temp_in_library(
        &mut pkg,
        explicit_db,
        config_override,
        bib_file,
        library,
        superscript,
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Upgraded {} temporary citation marker(s){}",
            rep.markers_upgraded,
            save_rep
                .as_ref()
                .map(|r| format!(" -> {}", r.destination.display()))
                .unwrap_or_default()
        );
        for w in &rep.warnings {
            if w == ZOTERO_WAL_UNCHECKPOINTED_WARNING {
                eprintln!("[WARNING] {w}");
            } else {
                println!("  [WARNING] {w}");
            }
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct CiteRelinkCliReport {
    pub report: RelinkPlainReport,
    pub custom_props_updated: bool,
    pub dry_run: bool,
    pub destination: Option<String>,
}

pub fn apply_cite_relink(
    pkg: &mut DocxPackage,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    library: Option<&str>,
    style: Option<&str>,
    dry_run: bool,
) -> Result<(RelinkPlainReport, bool), String> {
    apply_cite_relink_with_styles_dir(
        pkg,
        explicit_db,
        config_override,
        bib_file,
        library,
        style,
        None,
        true,
        dry_run,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn apply_cite_relink_with_styles_dir(
    pkg: &mut DocxPackage,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    library: Option<&str>,
    style: Option<&str>,
    styles_dir: Option<&Path>,
    allow_direct_file: bool,
    dry_run: bool,
) -> Result<(RelinkPlainReport, bool), String> {
    let entries = load_citation_library_for_upgrade_or_relink(
        pkg,
        explicit_db,
        config_override,
        bib_file,
        library,
    )?;

    let batch = pkg
        .read_parts_batch_strings(&[
            "word/document.xml",
            "word/footnotes.xml",
            "word/endnotes.xml",
        ])
        .map_err(|e| e.to_string())?;
    let mut parts_owned: Vec<(&str, &String)> = Vec::new();
    for fixed in [
        "word/document.xml",
        "word/footnotes.xml",
        "word/endnotes.xml",
    ] {
        if let Some(xml) = batch.get(fixed) {
            parts_owned.push((fixed, xml));
        }
    }
    let parts_ref: Vec<(&str, &str)> = parts_owned.iter().map(|(n, x)| (*n, x.as_str())).collect();
    let (updated_parts, mut rep) = relink_plain_citations_in_parts(&parts_ref, &entries, dry_run)
        .map_err(|e| e.to_string())?;

    let style_trimmed = style.map(str::trim).filter(|s| !s.is_empty());
    let (resolved_style_uri, preview_style) = match style_trimmed {
        Some(s) => {
            let resolved = if allow_direct_file {
                resolve_journal_style(s, styles_dir)
            } else {
                resolve_journal_style_slug_or_uri(s, styles_dir)
            };
            match resolved {
                Ok(r) => (Some(r.style_uri), Some(r.preview_style)),
                Err(_) => {
                    if let Ok(ps) = parse_preview_cite_style(s) {
                        let fallback_slug = match ps {
                            PreviewCiteStyle::AuthorYear => Some("chicago"),
                            PreviewCiteStyle::NatureNumeric => Some("nature"),
                            PreviewCiteStyle::IeeeNumeric => Some("ieee"),
                            PreviewCiteStyle::Apa7 => Some("apa7"),
                            PreviewCiteStyle::Gbt7714Numeric => Some("gbt7714-numeric"),
                            PreviewCiteStyle::Gbt7714AuthorYear => Some("gbt7714-author-year"),
                        };
                        let uri = fallback_slug
                            .and_then(|slug| {
                                resolve_journal_style_slug_or_uri(slug, styles_dir).ok()
                            })
                            .map(|r| r.style_uri)
                            .unwrap_or_else(|| s.to_string());
                        (Some(uri), Some(ps))
                    } else {
                        (Some(s.to_string()), None)
                    }
                }
            }
        }
        None => (None, None),
    };

    if !dry_run {
        if rep.markers_relinked > 0 {
            for (part_name, updated_xml) in updated_parts {
                pkg.set_part_string(&part_name, &updated_xml);
            }
            if let Some(ps) = preview_style {
                let sync_rep = apply_cite_sync_preview_with_opts(pkg, ps, false)?;
                rep.warnings.extend(sync_rep.warnings);
            }
        }
        let custom_props_updated = if let Some(ref uri) = resolved_style_uri {
            ensure_pkg_zotero_prefs(pkg, Some(uri.as_str()))?
        } else if rep.markers_relinked > 0 {
            ensure_pkg_zotero_prefs(pkg, None)?
        } else {
            false
        };
        Ok((rep, custom_props_updated))
    } else {
        Ok((rep, false))
    }
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_cite_relink(
    input: &Path,
    output: Option<&Path>,
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
    bib_file: Option<&Path>,
    library: Option<&str>,
    style: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let has_if_match = commit.expected_sha256.is_some();
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let mut diff_pkg = (dry_run && commit.diff).then(|| pkg.clone());
    let (report, custom_props_updated) = apply_cite_relink(
        &mut pkg,
        explicit_db,
        config_override,
        bib_file,
        library,
        style,
        dry_run,
    )?;
    let save_rep = if let Some(ref mut staged_pkg) = diff_pkg {
        let (staged_rep, staged_prefs) = apply_cite_relink(
            staged_pkg,
            explicit_db,
            config_override,
            bib_file,
            library,
            style,
            false,
        )?;
        if staged_rep.markers_relinked > 0 || staged_prefs || output.is_some() || has_if_match {
            commit_package(staged_pkg, input, dest, false, commit)?
        } else {
            None
        }
    } else if report.markers_relinked > 0
        || custom_props_updated
        || output.is_some()
        || has_if_match
    {
        commit_package(&mut pkg, input, dest, false, commit)?
    } else {
        None
    };

    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let cli_rep = CiteRelinkCliReport {
        report,
        custom_props_updated,
        dry_run,
        destination: save_rep.map(|r| r.destination.display().to_string()),
    };

    if json_out {
        emit_write_json_with_hashes(&cli_rep, &hashes)?;
    } else {
        let prefix = if cli_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let r = &cli_rep.report;
        println!(
            "{prefix} Relink scanned {} marker(s), relinked {} (high={}, medium={}, ambiguous={}, unmatched={}, references_parsed={}){}",
            r.markers_scanned,
            r.markers_relinked,
            r.high_confidence,
            r.medium_confidence,
            r.ambiguous,
            r.unmatched,
            r.references_parsed,
            cli_rep
                .destination
                .as_deref()
                .map(|d| format!(" -> {}", escape_terminal_text(d)))
                .unwrap_or_default()
        );
        for w in &r.warnings {
            println!("  [WARNING] {}", escape_terminal_text(w));
        }
    }
    Ok(())
}

pub fn apply_cite_unformat_endnote(pkg: &mut DocxPackage) -> Result<UnformatEndNoteReport, String> {
    let batch = pkg
        .read_parts_batch_strings(&[
            "word/document.xml",
            "word/footnotes.xml",
            "word/endnotes.xml",
        ])
        .map_err(|e| e.to_string())?;
    let mut parts_owned: Vec<(&str, &String)> = Vec::new();
    for fixed in [
        "word/document.xml",
        "word/footnotes.xml",
        "word/endnotes.xml",
    ] {
        if let Some(xml) = batch.get(fixed) {
            parts_owned.push((fixed, xml));
        }
    }
    let parts_ref: Vec<(&str, &str)> = parts_owned.iter().map(|(n, x)| (*n, x.as_str())).collect();
    let (updated_parts, rep) =
        unformat_endnote_citations_in_parts(&parts_ref).map_err(|e| e.to_string())?;
    for (part_name, updated_xml) in updated_parts {
        pkg.set_part_string(&part_name, &updated_xml);
    }
    Ok(rep)
}

pub fn cmd_cite_unformat_endnote(
    input: &Path,
    output: Option<&Path>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_cite_unformat_endnote(&mut pkg)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;

    if json_out {
        emit_write_json(&rep, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Unformatted {} EndNote field(s) (removed {} EndNote bibliography field(s)){}",
            rep.fields_unformatted,
            rep.bib_fields_removed,
            save_rep
                .as_ref()
                .map(|r| format!(" -> {}", r.destination.display()))
                .unwrap_or_default()
        );
        for w in &rep.warnings {
            if w == ZOTERO_WAL_UNCHECKPOINTED_WARNING {
                eprintln!("[WARNING] {w}");
            } else {
                println!("  [WARNING] {w}");
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// CSL Styles Discovery, Alias Catalog & Atomic Installation
// ---------------------------------------------------------------------------

pub fn apply_cite_styles_list(
    styles_dir: Option<&Path>,
    format_filter: Option<&str>,
    builtin_only: bool,
) -> Result<StyleListReport, String> {
    list_csl_styles(styles_dir, format_filter, builtin_only).map_err(|e| e.to_string())
}

pub fn cmd_cite_styles_list(
    styles_dir: Option<&Path>,
    format_filter: Option<&str>,
    builtin_only: bool,
    json_out: bool,
) -> Result<(), String> {
    let rep = apply_cite_styles_list(styles_dir, format_filter, builtin_only)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "CSL styles (dir={}, exists={}, installed={}, builtin={}):",
            rep.styles_dir.as_deref().unwrap_or("none"),
            rep.styles_dir_exists,
            rep.installed_count,
            rep.builtin_count
        );
        if rep.styles.is_empty() {
            println!("  (no matching styles; try `--builtin-only` or `--styles-dir <DIR>`)");
        } else {
            for s in &rep.styles {
                let fmt = s.citation_format.as_deref().unwrap_or("unknown");
                let status = if s.installed { "installed" } else { "catalog" };
                let aliases = if s.builtin_aliases.is_empty() {
                    String::new()
                } else {
                    format!(" aliases=[{}]", s.builtin_aliases.join(", "))
                };
                println!(
                    "  [{status}] {} ({fmt}) — {}{aliases}",
                    escape_terminal_text(&s.slug),
                    escape_terminal_text(&s.title)
                );
            }
        }
    }
    Ok(())
}

pub fn apply_cite_styles_search(
    query: &str,
    styles_dir: Option<&Path>,
) -> Result<StyleSearchReport, String> {
    search_csl_styles(query, styles_dir).map_err(|e| e.to_string())
}

pub fn apply_cite_styles_search_remote(
    query: &str,
    styles_dir: Option<&Path>,
    opts: &CslRemoteSearchOptions,
) -> Result<RemoteStyleSearchReport, String> {
    search_remote_csl_styles(query, styles_dir, opts).map_err(|e| e.to_string())
}

pub fn cmd_cite_styles_search(
    query: &str,
    styles_dir: Option<&Path>,
    json_out: bool,
) -> Result<(), String> {
    let rep = apply_cite_styles_search(query, styles_dir)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "Matches for '{}' ({} found):",
            escape_terminal_text(&rep.query),
            rep.total_matches
        );
        for s in &rep.matches {
            let fmt = s.citation_format.as_deref().unwrap_or("unknown");
            let status = if s.installed { "installed" } else { "catalog" };
            println!(
                "  [{status}] {} ({fmt}) — {} ({})",
                escape_terminal_text(&s.slug),
                escape_terminal_text(&s.title),
                escape_terminal_text(&s.id)
            );
        }
    }
    Ok(())
}

pub fn cmd_cite_styles_search_remote(
    query: &str,
    styles_dir: Option<&Path>,
    opts: &CslRemoteSearchOptions,
    json_out: bool,
) -> Result<(), String> {
    let rep = apply_cite_styles_search_remote(query, styles_dir, opts)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "Remote matches for '{}' from {} ({} found across {} index entries):",
            rep.query, rep.source, rep.total_matches, rep.total_index_entries
        );
        for s in &rep.matches {
            let fmt = s.citation_format.as_deref().unwrap_or("unknown");
            let status = if s.installed { "installed" } else { "remote" };
            let href = s.href.as_deref().unwrap_or("");
            if href.is_empty() {
                println!("  [{status}] {} ({fmt}) — {}", s.slug, s.title);
            } else {
                println!("  [{status}] {} ({fmt}) — {} ({href})", s.slug, s.title);
            }
        }
    }
    Ok(())
}

pub fn apply_cite_styles_info(
    style_or_file: &str,
    styles_dir: Option<&Path>,
) -> Result<wordx_cite::CslStyleInfo, String> {
    get_csl_style_info(style_or_file, styles_dir).map_err(|e| e.to_string())
}

pub fn cmd_cite_styles_info(
    style_or_file: &str,
    styles_dir: Option<&Path>,
    json_out: bool,
) -> Result<(), String> {
    let info = apply_cite_styles_info(style_or_file, styles_dir)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&info).map_err(|e| e.to_string())?
        );
    } else {
        println!("Title: {}", info.title);
        println!("ID: {}", info.id);
        println!("Slug: {}", info.slug);
        println!(
            "Format: {} | Locale: {} | Installed: {}",
            info.citation_format.as_deref().unwrap_or("unknown"),
            info.default_locale.as_deref().unwrap_or("en-US"),
            info.installed
        );
        if let Some(ref p) = info.path {
            println!("Path: {p}");
        }
        if !info.builtin_aliases.is_empty() {
            println!("Aliases: {}", info.builtin_aliases.join(", "));
        }
        if let Some(ref issn) = info.issn {
            println!("ISSN: {issn}");
        }
        if let Some(ref parent) = info.independent_parent {
            println!("Independent Parent: {parent}");
        }
    }
    Ok(())
}

pub fn apply_cite_styles_install(
    csl_file: &Path,
    styles_dir: Option<&Path>,
    dry_run: bool,
) -> Result<StyleInstallReport, String> {
    install_csl_style(csl_file, styles_dir, dry_run).map_err(|e| e.to_string())
}

pub fn cmd_cite_styles_install(
    csl_file: &Path,
    styles_dir: Option<&Path>,
    dry_run: bool,
    json_out: bool,
) -> Result<(), String> {
    let rep = apply_cite_styles_install(csl_file, styles_dir, dry_run)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Installed '{}' ({}) -> {}",
            rep.style.title, rep.style.slug, rep.destination_path
        );
    }
    Ok(())
}

pub fn apply_cite_styles_fetch(
    slug_or_url: &str,
    styles_dir: Option<&Path>,
    opts: &CslFetchOptions,
) -> Result<StyleFetchReport, String> {
    fetch_csl_style(slug_or_url, styles_dir, opts).map_err(|e| e.to_string())
}

pub fn cmd_cite_styles_fetch(
    slug_or_url: &str,
    styles_dir: Option<&Path>,
    opts: &CslFetchOptions,
    json_out: bool,
) -> Result<(), String> {
    let rep = apply_cite_styles_fetch(slug_or_url, styles_dir, opts)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Fetched '{}' ({}) from {} -> {}",
            rep.style.title, rep.style.slug, rep.fetched_url, rep.destination_path
        );
    }
    Ok(())
}

pub fn apply_cite_styles_remove(
    slug_or_name: &str,
    styles_dir: Option<&Path>,
    dry_run: bool,
) -> Result<StyleRemoveReport, String> {
    remove_csl_style(slug_or_name, styles_dir, dry_run).map_err(|e| e.to_string())
}

pub fn cmd_cite_styles_remove(
    slug_or_name: &str,
    styles_dir: Option<&Path>,
    dry_run: bool,
    json_out: bool,
) -> Result<(), String> {
    let rep = apply_cite_styles_remove(slug_or_name, styles_dir, dry_run)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Removed CSL style '{}' ({})",
            rep.slug, rep.removed_path
        );
    }
    Ok(())
}

pub fn apply_cite_import_with_opts(
    files: &[std::path::PathBuf],
    opts: &CiteImportOptions,
) -> Result<ZoteroImportReport, String> {
    let mut rep = import_bib_files_to_zotero_with_opts(files, opts).map_err(|e| e.to_string())?;
    if opts.skip_duplicates
        && rep.sqlite_db.is_some()
        && let Ok(backend) =
            ZoteroSqliteBackend::discover_and_open(opts.db.as_deref(), opts.config_db.as_deref())
        && backend.wal_uncheckpointed_warning()
        && !rep
            .warnings
            .iter()
            .any(|w| w == ZOTERO_WAL_UNCHECKPOINTED_WARNING)
    {
        rep.warnings
            .push(ZOTERO_WAL_UNCHECKPOINTED_WARNING.to_string());
    }
    Ok(rep)
}

pub fn cmd_cite_import_with_opts(
    files: &[std::path::PathBuf],
    opts: &CiteImportOptions,
    json_out: bool,
) -> Result<(), String> {
    let rep = apply_cite_import_with_opts(files, opts)?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        let col_note = rep
            .collection
            .as_deref()
            .map(|c| format!(" into collection '{c}'"))
            .unwrap_or_default();
        println!(
            "{prefix} Processed {} item(s): {} imported, {} skipped (port {}){col_note}",
            rep.total_parsed, rep.imported_count, rep.skipped_count, rep.port
        );
        if let Some(ref db_label) = rep.sqlite_db {
            println!("  SQLite dedup source: {db_label}");
        }
        for s in &rep.skipped_items {
            println!(
                "  [SKIP] {} ({}) — {}{}",
                s.key,
                s.reason,
                s.title,
                s.matched_existing_key
                    .as_deref()
                    .map(|k| format!(" (matched {k})"))
                    .unwrap_or_default()
            );
        }
        for w in &rep.warnings {
            if w == ZOTERO_WAL_UNCHECKPOINTED_WARNING {
                eprintln!("[WARNING] {w}");
            } else {
                println!("  [WARNING] {w}");
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct CiteSwitchStyleOptions {
    pub style: String,
    pub locale: Option<String>,
    pub sync_preview: bool,
    pub with_bib: bool,
    pub init_bib_after: Option<String>,
    pub styles_dir: Option<std::path::PathBuf>,
    pub auto_fetch: bool,
    pub source: Option<String>,
    pub repo_url: Option<String>,
    pub allow_http: bool,
    pub configured_sources: std::collections::BTreeMap<String, CslSourceOverride>,
    pub dry_run: bool,
    pub disallow_direct_csl_file: bool,
    pub sandbox_csl_loading: bool,
}

#[derive(Debug, Serialize)]
pub struct CiteSwitchStyleReport {
    pub style_input: String,
    pub style_id: String,
    pub slug: String,
    pub title: String,
    pub citation_format: String,
    pub preview_style: PreviewCiteStyle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    pub locale: String,
    pub installed_in_zotero: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub styles_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_alias: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_fetched: Option<StyleFetchReport>,
    pub prefs_changed: bool,
    pub custom_props_created: bool,
    pub prefs: ZoteroPrefs,
    pub sync_preview: bool,
    pub with_bib: bool,
    pub bib_initialized: bool,
    pub fields_scanned: usize,
    pub fields_updated: usize,
    pub unique_references: usize,
    pub bib_entries_updated: usize,
    pub preview_changes: Vec<SyncPreviewItem>,
    pub warnings: Vec<String>,
    pub dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
}

fn validate_package_parts_for_cite(pkg: &DocxPackage) -> Result<(), String> {
    for part in [
        "[Content_Types].xml",
        "_rels/.rels",
        "docProps/custom.xml",
        "word/document.xml",
        "word/footnotes.xml",
        "word/endnotes.xml",
    ] {
        if pkg.has_part(part) {
            let xml = pkg.read_part_string(part).map_err(|e| e.to_string())?;
            verify_well_formed_xml(&xml).map_err(|e| format!("{part}: {e}"))?;
        }
    }
    for cite_part in [
        "word/document.xml",
        "word/footnotes.xml",
        "word/endnotes.xml",
    ] {
        if pkg.has_part(cite_part) {
            let xml = pkg.read_part_string(cite_part).map_err(|e| e.to_string())?;
            let idx = DocumentIndex::parse(&xml).map_err(|e| format!("{cite_part}: {e}"))?;
            if !idx.ignorable_ok {
                return Err(format!(
                    "{cite_part}: missing mc:Ignorable namespaces {:?}",
                    idx.missing_ignorable_prefixes
                ));
            }
            let cite_rep = validate_citations(&xml, &idx);
            if !cite_rep.is_ok() {
                return Err(format!(
                    "{cite_part}: {} corrupted citation field(s) (first: {})",
                    cite_rep.errors.len(),
                    cite_rep.errors[0].message
                ));
            }
        }
    }
    Ok(())
}

fn infer_preview_style_from_csl_info(info: &wordx_cite::CslStyleInfo) -> PreviewCiteStyle {
    let low = info.slug.to_ascii_lowercase();
    let is_zh = info
        .default_locale
        .as_deref()
        .is_some_and(|l| l.to_ascii_lowercase().starts_with("zh"))
        || low.contains("gb7714")
        || low.contains("gbt7714")
        || low.contains("gb-t-7714");
    let is_numeric = info
        .citation_format
        .as_deref()
        .is_some_and(|f| f.eq_ignore_ascii_case("numeric"))
        || (info.citation_format.is_none() && (low.contains("numeric") || low.contains("number")));
    if is_zh {
        return if is_numeric {
            PreviewCiteStyle::Gbt7714Numeric
        } else {
            PreviewCiteStyle::Gbt7714AuthorYear
        };
    }
    if low.contains("ieee") || low.contains("vancouver") {
        return PreviewCiteStyle::IeeeNumeric;
    }
    if low == "apa" || low.starts_with("apa-") || low == "apa7" {
        return PreviewCiteStyle::Apa7;
    }
    if is_numeric {
        PreviewCiteStyle::NatureNumeric
    } else {
        PreviewCiteStyle::AuthorYear
    }
}

pub fn apply_cite_switch_style(
    pkg: &mut DocxPackage,
    opts: &CiteSwitchStyleOptions,
) -> Result<CiteSwitchStyleReport, String> {
    let mut auto_fetched: Option<StyleFetchReport> = None;
    let resolve_style_ref = |style_ref: &str| {
        if opts.disallow_direct_csl_file {
            resolve_journal_style_slug_or_uri(style_ref, opts.styles_dir.as_deref())
        } else {
            resolve_journal_style(style_ref, opts.styles_dir.as_deref())
        }
    };
    let initial_resolved = resolve_style_ref(&opts.style);
    let resolved = match initial_resolved {
        Ok(r) if r.installed || !opts.auto_fetch => r,
        Ok(r) => {
            let fetch_rep = fetch_csl_style(
                &opts.style,
                opts.styles_dir.as_deref(),
                &CslFetchOptions {
                    source: opts.source.clone(),
                    repo_url: opts.repo_url.clone(),
                    allow_http: opts.allow_http,
                    dry_run: opts.dry_run,
                    configured_sources: opts.configured_sources.clone(),
                },
            )
            .map_err(|e| e.to_string())?;
            let slug = fetch_rep.style.slug.clone();
            auto_fetched = Some(fetch_rep.clone());
            if !opts.dry_run {
                resolve_journal_style_slug_or_uri(&slug, opts.styles_dir.as_deref())
                    .or_else(|_| resolve_style_ref(&opts.style))
                    .map_err(|e| e.to_string())?
            } else {
                ResolvedJournalStyle {
                    style_uri: fetch_rep.style.id.clone(),
                    slug: fetch_rep.style.slug.clone(),
                    title: fetch_rep.style.title.clone(),
                    default_locale: fetch_rep
                        .style
                        .default_locale
                        .clone()
                        .unwrap_or_else(|| r.default_locale.clone()),
                    citation_format: fetch_rep
                        .style
                        .citation_format
                        .clone()
                        .unwrap_or_else(|| r.citation_format.clone()),
                    preview_style: infer_preview_style_from_csl_info(&fetch_rep.style),
                    installed: fetch_rep.overwrote_existing,
                    installed_path: if fetch_rep.overwrote_existing {
                        Some(fetch_rep.destination_path.clone())
                    } else {
                        None
                    },
                    matched_alias: r.matched_alias,
                }
            }
        }
        Err(err) => {
            if !opts.auto_fetch {
                return Err(err.to_string());
            }
            let fetch_rep = fetch_csl_style(
                &opts.style,
                opts.styles_dir.as_deref(),
                &CslFetchOptions {
                    source: opts.source.clone(),
                    repo_url: opts.repo_url.clone(),
                    allow_http: opts.allow_http,
                    dry_run: opts.dry_run,
                    configured_sources: opts.configured_sources.clone(),
                },
            )
            .map_err(|e| e.to_string())?;
            let slug = fetch_rep.style.slug.clone();
            auto_fetched = Some(fetch_rep.clone());
            if !opts.dry_run {
                resolve_journal_style_slug_or_uri(&slug, opts.styles_dir.as_deref())
                    .map_err(|e| e.to_string())?
            } else {
                ResolvedJournalStyle {
                    style_uri: fetch_rep.style.id.clone(),
                    slug: fetch_rep.style.slug.clone(),
                    title: fetch_rep.style.title.clone(),
                    default_locale: fetch_rep
                        .style
                        .default_locale
                        .clone()
                        .unwrap_or_else(|| "en-US".to_string()),
                    citation_format: fetch_rep
                        .style
                        .citation_format
                        .clone()
                        .unwrap_or_else(|| "author-date".to_string()),
                    preview_style: infer_preview_style_from_csl_info(&fetch_rep.style),
                    installed: fetch_rep.overwrote_existing,
                    installed_path: if fetch_rep.overwrote_existing {
                        Some(fetch_rep.destination_path.clone())
                    } else {
                        None
                    },
                    matched_alias: None,
                }
            }
        }
    };
    let styles_dir_display = discover_zotero_styles_dir(opts.styles_dir.as_deref(), None)
        .map(|d| redact_home_path(&d.display().to_string()));
    let effective_locale = opts
        .locale
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| resolved.default_locale.clone());

    let doc_xml_initial = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx_initial = DocumentIndex::parse(&doc_xml_initial).map_err(|e| e.to_string())?;
    let mut has_existing_bib =
        detect_citations_in_part("word/document.xml", &doc_xml_initial, &idx_initial)
            .iter()
            .any(|c| c.kind == CitationKind::ZoteroBibl);
    if !has_existing_bib {
        for extra in ["word/footnotes.xml", "word/endnotes.xml"] {
            if pkg.has_part(extra) {
                let exml = pkg.read_part_string(extra).map_err(|e| e.to_string())?;
                let eidx = DocumentIndex::parse(&exml).map_err(|e| e.to_string())?;
                if detect_citations_in_part(extra, &exml, &eidx)
                    .iter()
                    .any(|c| c.kind == CitationKind::ZoteroBibl)
                {
                    has_existing_bib = true;
                    break;
                }
            }
        }
    }

    let had_custom_props_before = pkg.has_part("docProps/custom.xml");
    let mut warnings = Vec::new();
    let mut bib_initialized = false;

    if let Some(after_sel) = opts
        .init_bib_after
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if has_existing_bib {
            warnings.push(
                "ADDIN ZOTERO_BIBL already exists in word/document.xml; skipped --init-bib-after"
                    .to_string(),
            );
        } else {
            apply_cite_bib_init(pkg, Some(after_sel), Some(&resolved.style_uri))?;
            bib_initialized = true;
        }
    }

    let patch = ZoteroPrefsPatch {
        style_id: Some(resolved.style_uri.clone()),
        locale: Some(effective_locale.clone()),
        has_bibliography: if has_existing_bib || bib_initialized {
            Some(true)
        } else {
            None
        },
        ..Default::default()
    };
    let (mut prefs, mut prefs_changed, prefs_created) = apply_cite_prefs_set(pkg, &patch)?;
    let mut custom_props_created =
        prefs_created || (!had_custom_props_before && pkg.has_part("docProps/custom.xml"));

    let (
        engine,
        fields_scanned,
        fields_updated,
        unique_references,
        bib_entries_updated,
        preview_changes,
    ) = if opts.sync_preview {
        let mut used_engine: Option<String> = None;
        let mut preview_rep: Option<SyncPreviewReport> = None;
        if let Some(ref inst_path) = resolved.installed_path {
            let expanded = expand_tilde(Path::new(inst_path));
            let candidate = if expanded.is_file() {
                Some(expanded)
            } else if !opts.disallow_direct_csl_file {
                let direct = expand_tilde(Path::new(opts.style.trim()));
                if direct.is_file() { Some(direct) } else { None }
            } else {
                None
            };
            if let Some(csl_path) = candidate {
                let compiled_res = if opts.sandbox_csl_loading {
                    CompiledCslStyle::from_file_sandboxed(&csl_path, opts.styles_dir.as_deref())
                } else {
                    CompiledCslStyle::from_file(&csl_path, opts.styles_dir.as_deref())
                };
                match compiled_res {
                    Ok(mut compiled) if !compiled.is_stub() => {
                        if opts.locale.as_deref().is_some_and(|l| !l.trim().is_empty()) {
                            compiled.set_locale_override(&effective_locale);
                        }
                        let rep = apply_cite_sync_preview_with_compiled_csl(
                            pkg,
                            &compiled,
                            SyncPreviewOptions {
                                with_bib: opts.with_bib,
                                bilingual: false,
                                author_case: AuthorCase::Upper,
                            },
                        )?;
                        warnings.extend(rep.warnings.iter().cloned());
                        used_engine = Some("csl-1.0.2".to_string());
                        preview_rep = Some(rep);
                    }
                    Ok(_) => {
                        // Minimal stub .csl without layout nodes: preserve seamless builtin preview.
                    }
                    Err(err) => {
                        warnings.push(format!(
                            "CSL 1.0.2 engine fallback to builtin preview ({:?}): {err}",
                            resolved.preview_style
                        ));
                    }
                }
            }
        }
        let preview_rep = match preview_rep {
            Some(rep) => rep,
            None => {
                used_engine = Some("builtin".to_string());
                let rep =
                    apply_cite_sync_preview_with_opts(pkg, resolved.preview_style, opts.with_bib)?;
                warnings.extend(rep.warnings.iter().cloned());
                rep
            }
        };
        if preview_rep.bib_entries_updated > 0 && prefs.has_bibliography != Some(true) {
            let bib_patch = ZoteroPrefsPatch {
                has_bibliography: Some(true),
                ..Default::default()
            };
            let (updated, changed2, created2) = apply_cite_prefs_set(pkg, &bib_patch)?;
            prefs = updated;
            prefs_changed |= changed2;
            custom_props_created |= created2;
        }
        (
            used_engine,
            preview_rep.fields_scanned,
            preview_rep.fields_updated,
            preview_rep.unique_references,
            preview_rep.bib_entries_updated,
            preview_rep.changes,
        )
    } else {
        (None, 0, 0, 0, 0, Vec::new())
    };

    if !resolved.installed {
        let dir_hint = styles_dir_display
            .as_deref()
            .unwrap_or("default Zotero styles directory");
        warnings.push(format!(
            "style '{}' ({}) is not installed in local Zotero styles directory ({dir_hint}); install the .csl file before refreshing in desktop Zotero",
            resolved.slug, resolved.style_uri
        ));
    }
    if opts.with_bib && !has_existing_bib && !bib_initialized {
        warnings.push(
            "--with-bib was requested, but no ADDIN ZOTERO_BIBL field exists in word/document.xml (use --init-bib-after <PARA> to insert one)"
                .to_string(),
        );
    }

    validate_package_parts_for_cite(pkg)?;

    Ok(CiteSwitchStyleReport {
        style_input: opts.style.clone(),
        style_id: resolved.style_uri,
        slug: resolved.slug,
        title: resolved.title,
        citation_format: resolved.citation_format,
        preview_style: resolved.preview_style,
        engine,
        locale: effective_locale,
        installed_in_zotero: resolved.installed,
        installed_path: resolved.installed_path.map(|p| redact_home_path(&p)),
        styles_dir: styles_dir_display,
        matched_alias: resolved.matched_alias,
        auto_fetched,
        prefs_changed,
        custom_props_created,
        prefs,
        sync_preview: opts.sync_preview,
        with_bib: opts.with_bib,
        bib_initialized,
        fields_scanned,
        fields_updated,
        unique_references,
        bib_entries_updated,
        preview_changes,
        warnings,
        dry_run: false,
        destination: None,
    })
}

pub fn cmd_cite_switch_style(
    input: &Path,
    output: Option<&Path>,
    opts: &CiteSwitchStyleOptions,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut effective_opts = opts.clone();
    effective_opts.dry_run = effective_opts.dry_run || dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let mut rep = apply_cite_switch_style(&mut pkg, &effective_opts)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    rep.dry_run = dry_run;
    rep.destination = save_rep.map(|r| redact_home_path(&r.destination.display().to_string()));

    if json_out {
        emit_write_json_with_hashes(&rep, &hashes)?;
    } else {
        let prefix = if rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Switched citation style -> {} ({}, locale={}, preview={:?}, installed_in_zotero={}, prefs_chunks={})",
            escape_terminal_text(&rep.slug),
            escape_terminal_text(&rep.style_id),
            escape_terminal_text(&rep.locale),
            rep.preview_style,
            rep.installed_in_zotero,
            rep.prefs.chunk_count,
        );
        if rep.sync_preview {
            println!(
                "  preview sync: updated {}/{} field(s), {} unique ref(s), bib_entries_updated={}",
                rep.fields_updated,
                rep.fields_scanned,
                rep.unique_references,
                rep.bib_entries_updated,
            );
        }
        if rep.bib_initialized {
            println!("  initialized ADDIN ZOTERO_BIBL field in word/document.xml");
        }
        if let Some(ref dest_str) = rep.destination {
            println!("  saved -> {}", escape_terminal_text(dest_str));
        }
        for w in &rep.warnings {
            if w == ZOTERO_WAL_UNCHECKPOINTED_WARNING {
                eprintln!("[WARNING] {w}");
            } else {
                println!("  [WARNING] {}", escape_terminal_text(w));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct CiteMergeCliReport {
    pub report: CiteMergeReport,
    pub dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
}

pub fn apply_cite_merge(
    pkg: &mut DocxPackage,
    fields: &[String],
    adjacent: bool,
    style_mode: Option<&str>,
) -> Result<CiteMergeReport, String> {
    let parsed_style = match style_mode.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(parse_preview_cite_style(raw)?),
        None => None,
    };
    let mut part_pairs = Vec::new();
    for fixed in [
        "word/document.xml",
        "word/footnotes.xml",
        "word/endnotes.xml",
    ] {
        if pkg.has_part(fixed) {
            let xml = pkg.read_part_string(fixed).map_err(|e| e.to_string())?;
            part_pairs.push((fixed.to_string(), xml));
        }
    }
    let parts_ref: Vec<(&str, &str)> = part_pairs
        .iter()
        .map(|(n, x)| (n.as_str(), x.as_str()))
        .collect();
    let opts = CiteMergeOptions {
        field_ids: fields.to_vec(),
        adjacent,
        style_mode: parsed_style,
    };
    let (updated_parts, rep) =
        merge_zotero_citation_fields_in_parts(&parts_ref, &opts).map_err(|e| e.to_string())?;
    for (part_name, updated_xml) in updated_parts {
        pkg.set_part_string(&part_name, &updated_xml);
    }
    Ok(rep)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_cite_merge(
    input: &Path,
    output: Option<&Path>,
    fields: &[String],
    adjacent: bool,
    style_mode: Option<&str>,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let rep = apply_cite_merge(&mut pkg, fields, adjacent, style_mode)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    let hashes = WriteHashes::from_commit(dest, dry_run, save_rep.as_ref());
    let cli_rep = CiteMergeCliReport {
        report: rep,
        dry_run,
        destination: save_rep.map(|r| redact_home_path(&r.destination.display().to_string())),
    };

    if json_out {
        emit_write_json_with_hashes(&cli_rep, &hashes)?;
    } else {
        let prefix = if cli_rep.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Merged {} citation group(s) (absorbed {} field(s), deduplicated {} item(s)){}",
            cli_rep.report.groups_merged,
            cli_rep.report.fields_absorbed,
            cli_rep.report.duplicates_removed,
            cli_rep
                .destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default()
        );
        for g in &cli_rep.report.groups {
            println!(
                "  {}: target #{} ({}) absorbed {:?} -> '{}'",
                g.part,
                g.target_field_index,
                g.target_citation_id.as_deref().unwrap_or("-"),
                g.absorbed_field_indices,
                g.display_text
            );
        }
        for w in &cli_rep.report.warnings {
            println!("  [WARNING] {w}");
        }
    }
    Ok(())
}

#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    reason = "test fixture helper opening writable temporary SQLite databases"
)]
pub(crate) fn open_test_sqlite(path: &Path) -> Result<rusqlite::Connection, rusqlite::Error> {
    rusqlite::Connection::open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    fn temp_dir(tag: &str) -> crate::config::TempDirGuard {
        crate::config::TempDirGuard::create_unique(&format!("wordx_cite_switch_{tag}"))
    }

    fn sample_bib_entry(key: &str, family: &str, given: &str, year: &str) -> BibEntry {
        BibEntry {
            key: key.to_string(),
            uri: format!("http://zotero.org/users/1/items/{key}"),
            title: format!("Numerical Solver Study {key}"),
            first_author: family.to_string(),
            year: year.to_string(),
            csl_json: serde_json::json!({
                "id": key,
                "type": "article-journal",
                "title": format!("Numerical Solver Study {key}"),
                "author": [{ "family": family, "given": given }],
                "container-title": "Journal of Computational Physics",
                "volume": "37",
                "issue": "4",
                "page": "100-115",
                "issued": { "date-parts": [[year.parse::<i64>().unwrap_or(2024)]] }
            }),
        }
    }

    fn build_switch_style_fixture(include_bib: bool) -> DocxPackage {
        let e1 = sample_bib_entry("SMITH2022", "Smith", "Alice", "2022");
        let f1 = ZoteroLiveBuilder::build_field_xml("cid_doc_1", &[e1.clone()], "1", true).unwrap();
        let f_fn = ZoteroLiveBuilder::build_field_xml("cid_fn_1", &[e1], "1", true).unwrap();
        let bib_para = if include_bib {
            format!(
                r#"<w:p w14:paraId="11111114">{}</w:p>"#,
                build_zotero_bib_field_xml(&RunStyle::default())
            )
        } else {
            String::new()
        };

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
                r#"<Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/>"#,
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
            "word/_rels/document.xml.rels",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes" Target="footnotes.xml"/>"#,
                r#"</Relationships>"#,
            ),
        );
        pkg.set_part_string(
            "word/document.xml",
            &format!(
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
                    r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
                    r#"xmlns:wp14="http://schemas.microsoft.com/office/word/2010/wordprocessingDrawing" "#,
                    r#"mc:Ignorable="w14 wp14" "#,
                    r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
                    r#"<w:body>"#,
                    r#"<w:p w14:paraId="11111111"><w:r><w:t>Numerical errors affect convergence</w:t></w:r>{f1}<w:r><w:t>.</w:t></w:r></w:p>"#,
                    r#"<w:p w14:paraId="11111112"><w:r><w:t>References</w:t></w:r></w:p>"#,
                    r#"{bib_para}"#,
                    r#"<w:sectPr/></w:body></w:document>"#,
                ),
                f1 = f1,
                bib_para = bib_para,
            ),
        );
        pkg.set_part_string(
            "word/footnotes.xml",
            &format!(
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                    r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
                    r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
                    r#"mc:Ignorable="w14" "#,
                    r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
                    r#"<w:footnote w:id="1"><w:p w14:paraId="22222221"><w:r><w:t>Note </w:t></w:r>{f_fn}</w:p></w:footnote>"#,
                    r#"</w:footnotes>"#,
                ),
                f_fn = f_fn,
            ),
        );
        let nat_patch = ZoteroPrefsPatch {
            style_id: Some("http://www.zotero.org/styles/nature".to_string()),
            locale: Some("en-US".to_string()),
            ..Default::default()
        };
        let _ = apply_cite_prefs_set(&mut pkg, &nat_patch).unwrap();
        pkg
    }

    fn write_minimal_csl(
        dir: &Path,
        filename: &str,
        id: &str,
        title: &str,
        fmt: &str,
        locale: &str,
    ) {
        let xml = format!(
            concat!(
                r#"<?xml version="1.0" encoding="utf-8"?>"#,
                r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="{locale}">"#,
                r#"<info><title>{title}</title><id>{id}</id><category citation-format="{fmt}"/></info>"#,
                r#"<citation><layout/></citation></style>"#,
            ),
            locale = locale,
            title = title,
            id = id,
            fmt = fmt,
        );
        fs::write(dir.join(filename), xml).unwrap();
    }

    #[test]
    fn switch_style_nature_to_gbt7714_numeric_with_bib_and_apa7_chunking() {
        let dir = temp_dir("e2e");
        let styles_dir = dir.join("styles");
        fs::create_dir_all(&styles_dir).unwrap();
        write_minimal_csl(
            &styles_dir,
            "chinese-gb7714-2015-numeric.csl",
            "http://www.zotero.org/styles/chinese-gb7714-2015-numeric",
            "China National Standard GB/T 7714-2015 (numeric, 中文)",
            "numeric",
            "zh-CN",
        );

        let mut pkg = build_switch_style_fixture(false);

        // 1. Switch nature -> gbt7714-numeric + init bib after References + sync preview
        let rep = apply_cite_switch_style(
            &mut pkg,
            &CiteSwitchStyleOptions {
                style: "gbt7714-numeric".to_string(),
                locale: None,
                sync_preview: true,
                with_bib: true,
                init_bib_after: Some("p1".to_string()),
                styles_dir: Some(styles_dir.clone()),
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(
            rep.style_id,
            "http://www.zotero.org/styles/chinese-gb7714-2015-numeric"
        );
        assert_eq!(rep.locale, "zh-CN");
        assert!(rep.installed_in_zotero);
        assert!(rep.warnings.is_empty(), "{:?}", rep.warnings);
        assert!(rep.bib_initialized);
        assert_eq!(rep.fields_scanned, 2);
        assert_eq!(rep.fields_updated, 2);
        assert_eq!(rep.bib_entries_updated, 1);
        assert_eq!(rep.prefs.has_bibliography, Some(true));
        assert!(rep.prefs.chunk_count >= 1);

        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        let doc_idx = DocumentIndex::parse(&doc_xml).unwrap();
        let doc_cites = detect_citations_in_part("word/document.xml", &doc_xml, &doc_idx);
        assert!(doc_idx.ignorable_ok);
        assert!(doc_xml.contains(r#"mc:Ignorable="w14 wp14""#));
        assert_eq!(doc_idx.fields[0].display_text, "[1]");
        assert_eq!(doc_cites[1].kind, CitationKind::ZoteroBibl);
        assert!(doc_xml.contains("Journal of Computational Physics"));

        let fn_xml = pkg.read_part_string("word/footnotes.xml").unwrap();
        let fn_idx = DocumentIndex::parse(&fn_xml).unwrap();
        assert_eq!(fn_idx.fields[0].display_text, "[1]");

        // 2. Idempotent --init-bib-after skips duplicate bibliography
        let rep_apa = apply_cite_switch_style(
            &mut pkg,
            &CiteSwitchStyleOptions {
                style: "apa7".to_string(),
                locale: None,
                sync_preview: true,
                with_bib: true,
                init_bib_after: Some("p1".to_string()),
                styles_dir: Some(styles_dir),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!rep_apa.bib_initialized);
        assert!(!rep_apa.installed_in_zotero);
        assert!(
            rep_apa
                .warnings
                .iter()
                .any(|w| w.contains("already exists"))
        );
        assert!(rep_apa.warnings.iter().any(|w| w.contains("not installed")));
        assert_eq!(rep_apa.locale, "en-US");
        assert_eq!(rep_apa.preview_style, PreviewCiteStyle::Apa7);

        let doc_xml2 = pkg.read_part_string("word/document.xml").unwrap();
        let doc_idx2 = DocumentIndex::parse(&doc_xml2).unwrap();
        let doc_cites2 = detect_citations_in_part("word/document.xml", &doc_xml2, &doc_idx2);
        assert!(doc_idx2.ignorable_ok);
        assert_eq!(
            doc_cites2
                .iter()
                .filter(|c| c.kind == CitationKind::ZoteroBibl)
                .count(),
            1
        );
        assert!(doc_idx2.fields[0].display_text.contains("Smith"));

        // Verify strict <= 255 char chunking (after XML unescaping) in docProps/custom.xml
        let custom_xml = pkg.read_part_string("docProps/custom.xml").unwrap();
        verify_well_formed_xml(&custom_xml).unwrap();
        assert!(custom_xml.contains("ZOTERO_PREF_1"));
        let mut reader = Reader::from_str(&custom_xml);
        reader.config_mut().trim_text(false);
        let mut in_lpwstr = false;
        let mut chunk_buf = String::new();
        let mut lpwstr_count = 0usize;
        loop {
            match reader.read_event().unwrap() {
                Event::Eof => break,
                Event::Start(ref e) if e.local_name().as_ref() == "lpwstr" => {
                    in_lpwstr = true;
                    chunk_buf.clear();
                }
                Event::Text(ref e) if in_lpwstr => {
                    chunk_buf.push_str(&e.xml10_content());
                }
                Event::GeneralRef(ref e) if in_lpwstr => {
                    chunk_buf.push_str(&wordx_span::decode_general_ref(e).unwrap());
                }
                Event::End(ref e) if e.local_name().as_ref() == "lpwstr" => {
                    assert!(
                        chunk_buf.chars().count() <= 255,
                        "chunk len {} > 255: {}",
                        chunk_buf.chars().count(),
                        chunk_buf
                    );
                    lpwstr_count += 1;
                    in_lpwstr = false;
                }
                _ => {}
            }
        }
        assert!(lpwstr_count >= 1);
    }

    #[test]
    fn switch_style_dry_run_custom_uri_and_missing_csl_warning() {
        let dir = temp_dir("dry_run");
        let empty_styles = dir.join("empty_styles");
        fs::create_dir_all(&empty_styles).unwrap();
        let in_path = dir.join("input.docx");
        let out_path = dir.join("output.docx");

        let pkg = build_switch_style_fixture(false);
        pkg.save_atomic(
            &in_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let opts = CiteSwitchStyleOptions {
            style: "https://www.zotero.org/styles/custom-numeric-journal".to_string(),
            locale: Some("en-GB".to_string()),
            sync_preview: true,
            with_bib: false,
            init_bib_after: None,
            styles_dir: Some(empty_styles),
            ..Default::default()
        };
        cmd_cite_switch_style(
            &in_path,
            Some(&out_path),
            &opts,
            CommitOptions {
                dry_run: true,
                ..Default::default()
            },
            false,
        )
        .unwrap();
        assert!(!out_path.exists());

        cmd_cite_switch_style(
            &in_path,
            Some(&out_path),
            &opts,
            CommitOptions::default(),
            false,
        )
        .unwrap();
        assert!(out_path.is_file());

        let saved = DocxPackage::open(&out_path).unwrap();
        let custom_xml = saved.read_part_string("docProps/custom.xml").unwrap();
        let prefs = read_zotero_prefs(Some(&custom_xml)).unwrap().unwrap();
        assert_eq!(
            prefs.style_id.as_deref(),
            Some("https://www.zotero.org/styles/custom-numeric-journal")
        );
        assert_eq!(prefs.locale.as_deref(), Some("en-GB"));
    }

    #[test]
    fn cite_merge_adjacent_and_audit_duplicate_works_end_to_end() {
        let mut e1 = sample_bib_entry("SMITH2022", "Smith", "Alice", "2022");
        e1.csl_json["DOI"] = serde_json::json!("10.1038/s41558-022-0001-x");
        let mut e1_dup = sample_bib_entry("SMITH2022_B", "Smith", "Alice", "2022");
        e1_dup.csl_json["DOI"] = serde_json::json!("https://doi.org/10.1038/S41558-022-0001-X");
        let e2 = sample_bib_entry("HU2018", "Hu", "Yongyun", "2018");
        let e3 = sample_bib_entry("LEE2020", "Lee", "Sukyoung", "2020");

        let f1 = ZoteroLiveBuilder::build_field_xml("cid1", &[e1], "1", true).unwrap();
        let f2 = ZoteroLiveBuilder::build_field_xml("cid2", &[e2, e3], "2\u{2013}3", true).unwrap();
        let f3 = ZoteroLiveBuilder::build_field_xml("cid3", &[e1_dup], "4", true).unwrap();

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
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
        pkg.set_part_string(
            "word/document.xml",
            &format!(
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                    r#"<w:p><w:r><w:t>Circulation</w:t></w:r>{f1}<w:r><w:t xml:space="preserve">, </w:t></w:r>{f2}<w:r><w:t>.</w:t></w:r></w:p>"#,
                    r#"<w:p><w:r><w:t>Repeat</w:t></w:r>{f3}<w:r><w:t>.</w:t></w:r></w:p>"#,
                    r#"<w:sectPr/></w:body></w:document>"#,
                ),
                f1 = f1,
                f2 = f2,
                f3 = f3,
            ),
        );

        let audit_rep = apply_cite_audit(&pkg, None, None, None, None).unwrap();
        assert_eq!(audit_rep.duplicate_bibliography_works.len(), 1);
        assert_eq!(
            audit_rep.duplicate_bibliography_works[0].canonical_reason,
            "same_normalized_doi"
        );
        assert_eq!(
            audit_rep.duplicate_bibliography_works[0].item_keys,
            vec!["SMITH2022", "SMITH2022_B"]
        );

        let merge_rep = apply_cite_merge(&mut pkg, &[], true, Some("nature")).unwrap();
        assert_eq!(merge_rep.groups_merged, 1);
        assert_eq!(merge_rep.fields_absorbed, 1);
        assert_eq!(merge_rep.groups[0].display_text, "1\u{2013}3");
    }

    #[test]
    fn cite_sync_preview_patches_styles_xml_snaptogrid_in_ct_style_order_and_clears_cjk_layout_drift()
     {
        let e1 = sample_bib_entry("ZH1", "Zhang", "San", "2024");
        let f1 = ZoteroLiveBuilder::build_field_xml("cid1", &[e1], "[1]", false).unwrap();
        let bibl = concat!(
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_BIBL {"uncited":[]} CSL_BIBLIOGRAPHY </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>[1] Stale</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        );
        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<Types xmlns="http://schemas.openxmlformats.org/package/content-types">"#,
                r#"<Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/>"#,
                r#"<Default Extension="xml" ContentType="application/xml"/>"#,
                r#"<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>"#,
                r#"<Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>"#,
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
            "word/_rels/document.xml.rels",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>"#,
                r#"</Relationships>"#,
            ),
        );
        pkg.set_part_string(
            "word/styles.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
                r#"<w:style w:type="paragraph" w:styleId="Normal" w:default="1"><w:name w:val="Normal"/></w:style>"#,
                r#"<w:style w:type="paragraph" w:styleId="Bibliography"><w:name w:val="Bibliography"/><w:basedOn w:val="Normal"/><w:rPr><w:sz w:val="21"/></w:rPr></w:style>"#,
                r#"</w:styles>"#,
            ),
        );
        pkg.set_part_string(
            "word/document.xml",
            &format!(
                concat!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                    r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                    r#"<w:p><w:r><w:t>Test </w:t></w:r>{f1}</w:p>"#,
                    r#"{bibl}"#,
                    r#"<w:sectPr><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr></w:body></w:document>"#,
                ),
                f1 = f1,
                bibl = bibl,
            ),
        );

        let before =
            crate::commands::build_lint_issues(&pkg, wordx_review::LintProfile::Nature).unwrap();
        assert!(
            before.iter().any(|i| i.code == "CJK_LAYOUT_DRIFT"),
            "expected pre-sync CJK_LAYOUT_DRIFT: {before:?}"
        );

        apply_cite_sync_preview_with_options(
            &mut pkg,
            PreviewCiteStyle::Gbt7714Numeric,
            SyncPreviewOptions {
                with_bib: true,
                bilingual: false,
                author_case: AuthorCase::Upper,
            },
        )
        .unwrap();

        let styles_after = pkg.read_part_string("word/styles.xml").unwrap();
        let based_pos = styles_after.find(r#"<w:basedOn w:val="Normal"/>"#).unwrap();
        let ppr_pos = styles_after
            .find(r#"<w:pPr><w:snapToGrid w:val="0"/></w:pPr>"#)
            .unwrap();
        let rpr_pos = styles_after
            .find(r#"<w:rPr><w:sz w:val="21"/></w:rPr>"#)
            .unwrap();
        assert!(
            based_pos < ppr_pos && ppr_pos < rpr_pos,
            "styles_after={styles_after}"
        );

        let after =
            crate::commands::build_lint_issues(&pkg, wordx_review::LintProfile::Nature).unwrap();
        assert!(
            !after.iter().any(|i| i.code == "CJK_LAYOUT_DRIFT"),
            "expected CJK_LAYOUT_DRIFT cleared: {after:?}"
        );
    }

    #[test]
    fn cite_auto_language_import_and_audit_findings_work_offline() {
        let dir = temp_dir("lang_audit");
        let bib_path = dir.join("refs.bib");
        fs::write(
            &bib_path,
            concat!(
                "@article{wang2024,\n",
                "  author = {王明},\n",
                "  title = {中文文档排版与索引方法},\n",
                "  journal = {软件学报},\n",
                "  year = {2024},\n",
                "  language = {中文}\n",
                "}\n",
                "@article{smith2023,\n",
                "  author = {Smith, Alice},\n",
                "  title = {Distributed Index Structures},\n",
                "  journal = {Journal of Systems Engineering},\n",
                "  year = {2023}\n",
                "}\n"
            ),
        )
        .unwrap();

        let parsed =
            wordx_cite::parse_cite_import_with_opts(std::slice::from_ref(&bib_path), true).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(
            parsed[0].csl_json.get("language").and_then(|v| v.as_str()),
            Some("zh-CN")
        );
        assert_eq!(
            parsed[1].csl_json.get("language").and_then(|v| v.as_str()),
            Some("en")
        );

        let import_rep = apply_cite_import_with_opts(
            std::slice::from_ref(&bib_path),
            &CiteImportOptions {
                auto_language: true,
                skip_duplicates: false,
                dry_run: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(import_rep.total_parsed, 2);
        assert!(import_rep.dry_run);

        // Audit findings (language, modified lock, ZOTERO_BIBL cross-check)
        // without external .bib or zotero.sqlite.
        let e_non_bcp = BibEntry {
            key: "KEYLANG1".to_string(),
            uri: "http://zotero.org/users/100/items/KEYLANG1".to_string(),
            title: "中文排版方法".to_string(),
            first_author: "王明".to_string(),
            year: "2024".to_string(),
            csl_json: serde_json::json!({
                "id": "KEYLANG1",
                "type": "article-journal",
                "title": "中文排版方法",
                "author": [{ "family": "王", "given": "明" }],
                "issued": { "date-parts": [[2024]] },
                "language": "chinese"
            }),
        };
        let e_missing_lang = BibEntry {
            key: "KEYLANG2".to_string(),
            uri: "http://zotero.org/users/100/items/KEYLANG2".to_string(),
            title: "Modular Compiler Design".to_string(),
            first_author: "Doe".to_string(),
            year: "2022".to_string(),
            csl_json: serde_json::json!({
                "id": "KEYLANG2",
                "type": "article-journal",
                "title": "Modular Compiler Design",
                "author": [{ "family": "Doe", "given": "Jane" }],
                "issued": { "date-parts": [[2022]] }
            }),
        };
        let f1 = ZoteroLiveBuilder::build_field_xml("cidLang1", &[e_non_bcp], "[1]", true)
            .unwrap()
            .replace("> [1]<", ">[99]<")
            .replace("><w:t>[1]</w:t>", "><w:t>[99]</w:t>");
        let f2 =
            ZoteroLiveBuilder::build_field_xml("cidLang2", &[e_missing_lang], "[2]", true).unwrap();
        let bibl_xml = concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_BIBL {"uncited":[["http://zotero.org/users/100/items/UNCIT9"]],"omitted":[["http://zotero.org/users/100/items/KEYLANG2"]],"custom":[]} CSL_BIBLIOGRAPHY </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>[1] 王明. 中文排版方法, 2024.</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#
        );

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
        );
        pkg.set_part_string(
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            &format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Claim </w:t></w:r>{f1}<w:r><w:t> and </w:t></w:r>{f2}</w:p><w:p>{bibl_xml}</w:p><w:sectPr/></w:body></w:document>"#
            ),
        );

        let audit_rep = apply_cite_audit_in_library(&pkg, None, None, None, None, None).unwrap();
        let codes: Vec<&str> = audit_rep.findings.iter().map(|f| f.code.as_str()).collect();
        assert!(
            codes.contains(&"ZOTERO_LANGUAGE_NON_BCP47"),
            "codes={codes:?}"
        );
        assert!(
            codes.contains(&"ZOTERO_LANGUAGE_MISSING"),
            "codes={codes:?}"
        );
        assert!(codes.contains(&"ZOTERO_MODIFIED_LOCK"), "codes={codes:?}");
        assert!(
            codes.contains(&"ZOTERO_BIBL_LOCK_OVERRIDE"),
            "codes={codes:?}"
        );
        assert!(
            codes.contains(&"ZOTERO_BIBL_UNCITED_ENTRY"),
            "codes={codes:?}"
        );
        assert!(
            codes.contains(&"ZOTERO_BIBL_MISSING_CITED"),
            "codes={codes:?}"
        );
        assert!(audit_rep.modified_lock_count >= 1);
    }

    #[test]
    fn cite_repair_unwraps_track_hazards_across_parts_and_stays_zero_touch() {
        let e1 = sample_bib_entry("TRACK1", "Lee", "Bob", "2021");
        let f_body =
            ZoteroLiveBuilder::build_field_xml("cidTrk1", &[e1.clone()], "1", true).unwrap();
        let f_fn = ZoteroLiveBuilder::build_field_xml("cidTrk2", &[e1], "1", true).unwrap();

        let empty_zip: Vec<u8> =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"
                .to_vec();
        let mut pkg = DocxPackage::from_bytes(empty_zip).unwrap();
        pkg.set_part_string(
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/footnotes.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footnotes+xml"/></Types>"#,
        );
        pkg.set_part_string(
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
        );
        pkg.set_part_string(
            "word/document.xml",
            &format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:ins w:id="10" w:author="Editor" w:date="2026-12-01T00:00:00Z"><w:r><w:t>Text </w:t></w:r>{f_body}</w:ins></w:p><w:sectPr/></w:body></w:document>"#
            ),
        );
        pkg.set_part_string(
            "word/footnotes.xml",
            &format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:id="1"><w:p><w:ins w:id="11" w:author="Editor" w:date="2026-12-01T00:00:00Z"><w:r><w:t>Note </w:t></w:r>{f_fn}</w:ins></w:p></w:footnote></w:footnotes>"#
            ),
        );

        let rep = apply_cite_repair_with_options(
            &mut pkg,
            RepairOptions {
                unwrap_track_hazards: true,
            },
        )
        .unwrap();
        assert_eq!(rep.unwrapped_track_hazards.len(), 2);
        assert!(rep.repairs_applied >= 2);
        assert_eq!(rep.parts_modified.len(), 2);

        // Second pass must be clean & zero-touch
        let mut pkg2 = DocxPackage::from_bytes(pkg.save_to_bytes().unwrap().0).unwrap();
        let rep2 = apply_cite_repair_with_options(
            &mut pkg2,
            RepairOptions {
                unwrap_track_hazards: true,
            },
        )
        .unwrap();
        assert_eq!(rep2.unwrapped_track_hazards.len(), 0);
        assert_eq!(rep2.repairs_applied, 0);
        assert!(pkg2.modified_part_names().is_empty());
    }

    #[test]
    fn cite_group_library_search_inject_edit_and_relink_preserve_group_uris() {
        let dir = temp_dir("group_relink");
        let db_path = dir.join("zotero.sqlite");
        let sql = concat!(
            "CREATE TABLE settings (setting TEXT, key TEXT, value TEXT);",
            "INSERT INTO settings VALUES ('account', 'userID', '12345678');",
            "CREATE TABLE libraries (libraryID INTEGER PRIMARY KEY, type TEXT NOT NULL, editable INTEGER, filesEditable INTEGER, archived INTEGER);",
            "INSERT INTO libraries VALUES (1, 'user', 1, 1, 0), (2, 'group', 1, 1, 0);",
            "CREATE TABLE groups (groupID INTEGER PRIMARY KEY, libraryID INTEGER NOT NULL, name TEXT NOT NULL, description TEXT);",
            "INSERT INTO groups VALUES (987654, 2, 'Shared Lab', '');",
            "CREATE TABLE itemTypes (itemTypeID INTEGER PRIMARY KEY, typeName TEXT);",
            "INSERT INTO itemTypes VALUES (1, 'journalArticle');",
            "CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY);",
            "CREATE TABLE items (itemID INTEGER PRIMARY KEY, itemTypeID INT, key TEXT, libraryID INT, dateModified TEXT);",
            "INSERT INTO items VALUES (10, 1, 'USER0010', 1, '2026-01-01'), (20, 1, 'GRP00020', 2, '2026-01-02'), (21, 1, 'GRP00021', 2, '2026-01-03');",
            "CREATE TABLE fieldsCombined (fieldID INTEGER PRIMARY KEY, fieldName TEXT);",
            "INSERT INTO fieldsCombined VALUES (1, 'title'), (2, 'date'), (3, 'publicationTitle'), (4, 'DOI');",
            "CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY, value TEXT);",
            "INSERT INTO itemDataValues VALUES (1, 'Personal Paper'), (2, '2020'), (3, 'Group Graph Algorithms'), (4, '2022'), (5, 'Group Matrix Solvers'), (6, '2023'), (7, 'Journal of Systems Engineering');",
            "CREATE TABLE itemData (itemID INT, fieldID INT, valueID INT);",
            "INSERT INTO itemData VALUES (10, 1, 1), (10, 2, 2), (20, 1, 3), (20, 2, 4), (20, 3, 7), (21, 1, 5), (21, 2, 6), (21, 3, 7);",
            "CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT);",
            "INSERT INTO creatorTypes VALUES (1, 'author');",
            "CREATE TABLE creators (creatorID INTEGER PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT);",
            "INSERT INTO creators VALUES (1, 'Ada', 'Lovelace', 0), (2, 'Alice', 'Smith', 0), (3, 'Bob', 'Zhang', 0);",
            "CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);",
            "INSERT INTO itemCreators VALUES (10, 1, 1, 0), (20, 2, 1, 0), (21, 3, 1, 0);"
        );
        let conn = open_test_sqlite(&db_path).expect("open test group sqlite db");
        conn.execute_batch(sql)
            .expect("seed test group sqlite fixture");

        let (_, libs) = list_zotero_libraries(Some(&db_path), None).unwrap();
        assert_eq!(libs.len(), 2);
        assert_eq!(libs[1].name, "Shared Lab");
        assert_eq!(libs[1].group_id, Some(987654));

        let (_, hits) = search_citations_data_with_bbt_and_library(
            "",
            10,
            Some(&db_path),
            None,
            None,
            &ZoteroSearchFilter::default(),
            false,
            None,
            Some("Shared Lab"),
        )
        .unwrap();
        assert_eq!(hits.len(), 2);
        assert!(
            hits.iter()
                .all(|e| e.uri.starts_with("http://zotero.org/groups/987654/items/"))
        );

        let docx_path = dir.join("group.docx");
        crate::commands::apply_new(
            &docx_path,
            "blank",
            "a4",
            Some("GroupTest"),
            Some("Tester"),
            false,
        )
        .unwrap();
        let mut pkg = DocxPackage::open(&docx_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>First sentence.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Second sentence (Smith, 2022).</w:t></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
        );

        let inj_rep = apply_cite_inject_with_bbt_and_library(
            &mut pkg,
            None,
            None,
            None,
            None,
            None,
            Some("p0"),
            None,
            None,
            &["GRP00020".to_string()],
            None,
            &[],
            CitationInsertMode::Live,
            Some(&db_path),
            None,
            None,
            false,
            None,
            None,
            Some("Shared Lab"),
            Some("http://www.zotero.org/styles/nature"),
            true,
            false,
            "Tester",
        )
        .unwrap();
        assert_eq!(
            inj_rep.uris,
            vec!["http://zotero.org/groups/987654/items/GRP00020"]
        );

        let edit_rep = apply_cite_edit_with_specs_in_library(
            &mut pkg,
            "0",
            &["GRP00021".to_string()],
            &[],
            None,
            None,
            None,
            None,
            false,
            None,
            None,
            Some(&db_path),
            None,
            None,
            Some("987654"),
        )
        .unwrap();
        assert_eq!(edit_rep.item_keys.len(), 2);
        let doc_after_edit = pkg.read_part_string("word/document.xml").unwrap();
        assert!(doc_after_edit.contains("http://zotero.org/groups/987654/items/GRP00020"));
        assert!(doc_after_edit.contains("http://zotero.org/groups/987654/items/GRP00021"));

        // Relink dry-run must leave document untouched
        let (dry_relink, dry_props) = apply_cite_relink(
            &mut pkg,
            Some(&db_path),
            None,
            None,
            Some("Shared Lab"),
            Some("nature"),
            true,
        )
        .unwrap();
        assert!(dry_relink.dry_run);
        assert!(!dry_props);
        assert_eq!(dry_relink.high_confidence + dry_relink.medium_confidence, 1);
        assert_eq!(dry_relink.markers_relinked, 0);
        assert_eq!(
            pkg.read_part_string("word/document.xml").unwrap(),
            doc_after_edit
        );

        // Relink live converts (Smith, 2022) to live Zotero field with group URI
        let (live_relink, _) = apply_cite_relink(
            &mut pkg,
            Some(&db_path),
            None,
            None,
            Some("Shared Lab"),
            Some("nature"),
            false,
        )
        .unwrap();
        assert_eq!(live_relink.markers_relinked, 1);
        let doc_after_relink = pkg.read_part_string("word/document.xml").unwrap();
        assert!(doc_after_relink.contains("ADDIN ZOTERO_ITEM CSL_CITATION"));
        assert!(
            !pkg.has_part("word/settings.xml")
                || !pkg
                    .read_part_string("word/settings.xml")
                    .unwrap()
                    .contains("updateFields")
        );

        // Second relink pass is a 0-match no-op
        let (relink_again, props_again) = apply_cite_relink(
            &mut pkg,
            Some(&db_path),
            None,
            None,
            Some("Shared Lab"),
            Some("nature"),
            false,
        )
        .unwrap();
        assert_eq!(relink_again.markers_relinked, 0);
        assert!(!props_again);
    }

    #[test]
    fn cite_wal_snapshot_and_warning_wiring_surface_live_wal_items() {
        let dir = temp_dir("wal_snap_cli");
        let db_path = dir.join("zotero.sqlite");
        {
            let writer = open_test_sqlite(&db_path).unwrap();
            writer
                .execute_batch(concat!(
                    "PRAGMA journal_mode = WAL;",
                    "PRAGMA wal_autocheckpoint = 0;",
                    "CREATE TABLE settings (setting TEXT, key TEXT, value TEXT);",
                    "INSERT INTO settings VALUES ('account', 'userID', '11111111');",
                    "CREATE TABLE itemTypes (itemTypeID INTEGER PRIMARY KEY, typeName TEXT);",
                    "INSERT INTO itemTypes VALUES (1, 'journalArticle');",
                    "CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY);",
                    "CREATE TABLE items (itemID INTEGER PRIMARY KEY, itemTypeID INT, key TEXT, dateModified TEXT);",
                    "INSERT INTO items VALUES (1, 1, 'BASE0001', '2026-01-01');",
                    "CREATE TABLE fieldsCombined (fieldID INTEGER PRIMARY KEY, fieldName TEXT);",
                    "INSERT INTO fieldsCombined VALUES (1, 'title'), (2, 'date');",
                    "CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY, value TEXT);",
                    "INSERT INTO itemDataValues VALUES (1, 'Base Paper'), (2, '2025');",
                    "CREATE TABLE itemData (itemID INT, fieldID INT, valueID INT);",
                    "INSERT INTO itemData VALUES (1, 1, 1), (1, 2, 2);",
                    "CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT);",
                    "INSERT INTO creatorTypes VALUES (1, 'author');",
                    "CREATE TABLE creators (creatorID INTEGER PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT);",
                    "INSERT INTO creators VALUES (1, 'Ada', 'Lovelace', 0);",
                    "CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);",
                    "INSERT INTO itemCreators VALUES (1, 1, 1, 0);"
                ))
                .unwrap();

            // Hold an exclusive WAL lock (like Zotero) so direct ?mode=ro fails while WAL contains UNCKPT01.
            writer
                .execute_batch(
                    "
                    PRAGMA locking_mode = EXCLUSIVE;
                    BEGIN IMMEDIATE;
                    INSERT INTO items VALUES (2, 1, 'UNCKPT01', '2026-02-01');
                    INSERT INTO itemDataValues VALUES (3, 'Uncheckpointed Live Paper');
                    INSERT INTO itemData VALUES (2, 1, 3), (2, 2, 2);
                    INSERT INTO itemCreators VALUES (2, 1, 1, 0);
                    COMMIT;
                    ",
                )
                .unwrap();

            let backend = ZoteroSqliteBackend::discover_and_open(Some(&db_path), None).unwrap();
            let info = backend.db_info().unwrap();
            assert!(info.wal_snapshot);
            assert!(!info.wal_uncheckpointed_warning);
            assert_eq!(info.citable_items, 2);

            cmd_cite_db_info_with_opts(Some(&db_path), None, false, false).unwrap();
            cmd_cite_db_info_with_opts(Some(&db_path), None, true, false).unwrap();

            let (_, hits, wal_warn) = search_citations_data_with_bbt_library_and_wal(
                "Uncheckpointed",
                10,
                Some(&db_path),
                None,
                None,
                &ZoteroSearchFilter::default(),
                false,
                None,
                None,
            )
            .unwrap();
            assert!(!wal_warn);
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].key, "UNCKPT01");

            let docx_path = dir.join("wal_audit.docx");
            crate::commands::apply_new(
                &docx_path,
                "blank",
                "a4",
                Some("Wal"),
                Some("Tester"),
                false,
            )
            .unwrap();
            let pkg = DocxPackage::open(&docx_path).unwrap();
            let (audit_rep, audit_wal_warn) =
                apply_cite_audit_in_library_with_wal(&pkg, Some(&db_path), None, None, None, None)
                    .unwrap();
            assert!(audit_rep.library_checked);
            assert!(!audit_wal_warn);

            assert!(ZOTERO_WAL_UNCHECKPOINTED_WARNING.contains("immutable=1"));
            assert!(ZOTERO_WAL_UNCHECKPOINTED_WARNING.contains("-wal"));

            drop(writer);
        }
    }

    #[test]
    fn cite_author_case_db_uri_drift_and_sync_itemdata_cli() {
        let dir_guard = temp_dir("author_case_sync_cli");
        let dir = dir_guard.path();

        // 1. parse_author_case & parse_csl_json_items_str (BOM array + {items:[]} + errors)
        assert_eq!(parse_author_case("upper").unwrap(), AuthorCase::Upper);
        assert_eq!(parse_author_case("title").unwrap(), AuthorCase::Title);
        assert!(parse_author_case("mixed").is_err());

        let bom_arr = "\u{FEFF}[{\"id\":\"DRFT0001\",\"language\":\"zh-CN\"}]";
        assert_eq!(parse_csl_json_items_str(bom_arr).unwrap().len(), 1);
        let obj_items = r#"{"items":[{"id":"DRFT0001","language":"zh-CN"}]}"#;
        assert_eq!(parse_csl_json_items_str(obj_items).unwrap().len(), 1);
        assert!(parse_csl_json_items_str("{}").is_err());

        // 2. Build synthetic SQLite DB with live item DRFT0001 (uppercase ZHAO, no language)
        let db_path = dir.join("zotero.sqlite");
        {
            let conn = open_test_sqlite(&db_path).unwrap();
            conn.execute_batch(concat!(
                "CREATE TABLE settings (setting TEXT, key TEXT, value TEXT);",
                "INSERT INTO settings VALUES ('account', 'userID', '99999');",
                "CREATE TABLE itemTypes (itemTypeID INTEGER PRIMARY KEY, typeName TEXT);",
                "INSERT INTO itemTypes VALUES (1, 'journalArticle');",
                "CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY);",
                "CREATE TABLE items (itemID INTEGER PRIMARY KEY, itemTypeID INT, key TEXT, dateModified TEXT);",
                "INSERT INTO items VALUES (1, 1, 'DRFT0001', '2026-01-01');",
                "CREATE TABLE fieldsCombined (fieldID INTEGER PRIMARY KEY, fieldName TEXT);",
                "INSERT INTO fieldsCombined VALUES (1, 'title'), (2, 'date');",
                "CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY, value TEXT);",
                "INSERT INTO itemDataValues VALUES (1, 'Synthetic Climate Study'), (2, '2025');",
                "CREATE TABLE itemData (itemID INT, fieldID INT, valueID INT);",
                "INSERT INTO itemData VALUES (1, 1, 1), (1, 2, 2);",
                "CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT);",
                "INSERT INTO creatorTypes VALUES (1, 'author');",
                "CREATE TABLE creators (creatorID INTEGER PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT);",
                "INSERT INTO creators VALUES (1, 'Ming', 'ZHAO', 0);",
                "CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);",
                "INSERT INTO itemCreators VALUES (1, 1, 1, 0);",
            ))
            .unwrap();
        }

        // 3. Build synthetic DOCX with Zotero citation pointing to live DB URI + ZOTERO_BIBL
        let docx_path = dir.join("manuscript.docx");
        crate::commands::apply_new(
            &docx_path,
            "blank",
            "a4",
            Some("CiteSync"),
            Some("Tester"),
            false,
        )
        .unwrap();
        let cite_json = serde_json::json!({
            "citationID": "c_sync_test1",
            "properties": { "formattedCitation": "[1]", "plainCitation": "[1]", "noteIndex": 0 },
            "citationItems": [{
                "id": "DRFT0001",
                "uris": ["http://zotero.org/users/99999/items/DRFT0001"],
                "itemData": {
                    "id": "DRFT0001",
                    "type": "article-journal",
                    "title": "Synthetic Climate Study",
                    "language": "zh-CN",
                    "author": [{ "family": "Zhao", "given": "Ming" }],
                    "issued": { "date-parts": [[2025]] },
                    "container-title": "Journal of Tests"
                }
            }],
            "schema": "https://github.com/citation-style-language/schema/raw/master/csl-citation.json"
        });
        let instr_cite = format!(
            " ADDIN ZOTERO_ITEM CSL_CITATION {} ",
            serde_json::to_string(&cite_json).unwrap()
        );
        let instr_bibl =
            r#" ADDIN ZOTERO_BIBL {"uncited":[],"omitted":[],"custom":[]} CSL_BIBLIOGRAPHY "#;
        let doc_xml = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>Body claim </w:t></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                r#"<w:r><w:instrText xml:space="preserve">{}</w:instrText></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
                r#"<w:r><w:t>[1]</w:t></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                r#"<w:r><w:instrText xml:space="preserve">{}</w:instrText></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
                r#"<w:r><w:t>Placeholder</w:t></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
            escape_xml_text(&instr_cite),
            escape_xml_text(instr_bibl),
        );
        let mut pkg = DocxPackage::open(&docx_path).unwrap();
        pkg.set_part_string("word/document.xml", &doc_xml);
        commit_package(
            &mut pkg,
            &docx_path,
            &docx_path,
            false,
            CommitOptions::default(),
        )
        .unwrap();

        // 4. cite audit --check-db-uri-drift detects ZOTERO_DB_URI_DRIFT, default does not
        let pkg_read = DocxPackage::open(&docx_path).unwrap();
        let (rep_default, _) = apply_cite_audit_in_library_with_wal_and_options(
            &pkg_read,
            Some(&db_path),
            None,
            None,
            None,
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        assert!(
            !rep_default
                .findings
                .iter()
                .any(|f| f.code == "ZOTERO_DB_URI_DRIFT")
        );
        let (rep_drift, _) = apply_cite_audit_in_library_with_wal_and_options(
            &pkg_read,
            Some(&db_path),
            None,
            None,
            None,
            None,
            CitationAuditOptions {
                check_db_uri_drift: true,
            },
        )
        .unwrap();
        assert!(
            rep_drift
                .findings
                .iter()
                .any(|f| f.code == "ZOTERO_DB_URI_DRIFT"
                    && f.item_key.as_deref() == Some("DRFT0001")),
            "expected ZOTERO_DB_URI_DRIFT: {:?}",
            rep_drift.findings
        );

        // 5. cite sync-preview --author-case title formats surname in Title Case
        cmd_cite_sync_preview(
            &docx_path,
            None,
            "gbt7714-numeric",
            true,
            false,
            "title",
            CommitOptions::default(),
            false,
        )
        .unwrap();
        let pkg_synced = DocxPackage::open(&docx_path).unwrap();
        let synced_xml = pkg_synced.read_part_string("word/document.xml").unwrap();
        assert!(synced_xml.contains("Zhao M"), "{synced_xml}");
        assert!(!synced_xml.contains("ZHAO M"), "{synced_xml}");

        // 6. cite sync-itemdata reads BOM CSL-JSON, merges fields, detaches stale URI, idempotent
        let json_path = dir.join("items.json");
        let payload = format!(
            "\u{FEFF}{}",
            serde_json::json!({
                "items": [{
                    "id": "DRFT0001",
                    "type": "article-journal",
                    "title": "Updated Climate Study",
                    "language": "zh-CN",
                    "author": [{ "family": "Zhao", "given": "Ming" }],
                    "issued": { "date-parts": [[2025]] },
                    "container-title": "Journal of Tests"
                }]
            })
        );
        fs::write(&json_path, payload).unwrap();

        cmd_cite_sync_itemdata(
            &docx_path,
            None,
            Some(&json_path),
            true,
            Vec::new(),
            CommitOptions::default(),
            false,
        )
        .unwrap();
        let mut pkg_after = DocxPackage::open(&docx_path).unwrap();
        let after_xml = pkg_after.read_part_string("word/document.xml").unwrap();
        assert!(after_xml.contains("Updated Climate Study"), "{after_xml}");
        assert!(
            after_xml.contains("http://zotero.org/users/local/0/items/DRFT0001"),
            "{after_xml}"
        );

        // Second sync-itemdata pass is zero-touch idempotent
        let csl_items = read_csl_json_items_file(&json_path).unwrap();
        let rep2 = apply_cite_sync_itemdata(
            &mut pkg_after,
            &csl_items,
            &SyncItemDataOptions {
                dry_run: false,
                detach_stale_uris: true,
                detach_uris: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(rep2.fields_updated, 0);
        assert_eq!(rep2.uris_detached, 0);
        assert!(pkg_after.modified_part_names().is_empty());
    }

    #[test]
    fn cite_remove_and_edit_allow_delete() {
        let dir_guard = crate::config::TempDirGuard::create_unique("wordx_cite_remove_edit");
        let dir = dir_guard.path();
        let docx_path = dir.join("cites.docx");
        crate::commands::apply_new(
            &docx_path,
            "blank",
            "a4",
            Some("Cites"),
            Some("Tester"),
            false,
        )
        .unwrap();

        let bib_path = dir.join("refs.bib");
        std::fs::write(
            &bib_path,
            concat!(
                "@article{Smith2020,\n  author = {Smith, Alice},\n  title = {Alpha},\n  journal = {J},\n  year = {2020}\n}\n",
                "@article{Jones2021,\n  author = {Jones, Bob},\n  title = {Beta},\n  journal = {J},\n  year = {2021}\n}\n",
            ),
        )
        .unwrap();

        let mut pkg = DocxPackage::open(&docx_path).unwrap();
        pkg.set_part_string(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>Claim one.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Claim two.</w:t></w:r></w:p>"#,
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

        cmd_cite_inject_with_bbt_and_library(
            &docx_path,
            None,
            None,
            None,
            None,
            None,
            None,
            Some("p0"),
            None,
            None,
            &["Smith2020".to_string(), "Jones2021".to_string()],
            Some("1,2"),
            None,
            None,
            None,
            None,
            None,
            false,
            None,
            CitationInsertMode::Live,
            None,
            None,
            Some(&bib_path),
            false,
            None,
            None,
            None,
            true,
            false,
            "Tester",
            CommitOptions::default(),
            false,
        )
        .unwrap();

        // Remove Jones2021 via cite remove --key Jones2021 (shrinks field to Smith2020)
        cmd_cite_remove(
            &docx_path,
            None,
            &[],
            &["Jones2021".to_string()],
            false,
            "Tester",
            false,
            false,
            Some("numeric"),
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let pkg_mid = DocxPackage::open(&docx_path).unwrap();
        let xml_mid = pkg_mid.read_part_string("word/document.xml").unwrap();
        assert!(xml_mid.contains("Smith"), "{xml_mid}");
        assert!(!xml_mid.contains("Jones2021"), "{xml_mid}");

        // Delete remaining single item via cite edit --allow-delete
        cmd_cite_edit_in_library_with_opts(
            &docx_path,
            None,
            "0",
            &[],
            &["Smith2020".to_string()],
            None,
            None,
            None,
            None,
            false,
            None,
            None,
            None,
            None,
            Some(&bib_path),
            None,
            true,
            CommitOptions::default(),
            false,
        )
        .unwrap();

        let pkg_after = DocxPackage::open(&docx_path).unwrap();
        let xml_after = pkg_after.read_part_string("word/document.xml").unwrap();
        assert!(!xml_after.contains("ADDIN ZOTERO_ITEM"), "{xml_after}");
    }

    #[test]
    fn switch_style_auto_fetch_installs_missing_style_and_respects_dry_run() {
        use std::net::TcpListener;

        let dir = temp_dir("switch_auto_fetch");
        let styles_dir = dir.join("styles");
        fs::create_dir_all(&styles_dir).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();

        let in_path = dir.join("paper.docx");
        let pkg = build_switch_style_fixture(false);
        pkg.save_atomic(
            &in_path,
            wordx_pkg::SaveOptions {
                session_backup: false,
                strip_quarantine: false,
                expected_sha256: None,
            },
        )
        .unwrap();

        let repo_tpl = format!("http://127.0.0.1:{port}/styles/{{slug}}.csl");

        // 1. SSRF loopback repo_url MUST be rejected in both dry-run and live auto_fetch
        let dry_opts = CiteSwitchStyleOptions {
            style: "mock-ocean-climate".to_string(),
            sync_preview: true,
            styles_dir: Some(styles_dir.clone()),
            auto_fetch: true,
            repo_url: Some(repo_tpl.clone()),
            allow_http: true,
            dry_run: true,
            ..Default::default()
        };
        let dry_err = cmd_cite_switch_style(
            &in_path,
            None,
            &dry_opts,
            CommitOptions {
                dry_run: true,
                ..Default::default()
            },
            false,
        )
        .unwrap_err();
        assert!(dry_err.contains("non-public"), "{dry_err}");
        assert!(!styles_dir.join("mock-ocean-climate.csl").exists());

        let live_opts = CiteSwitchStyleOptions {
            style: "mock-ocean-climate".to_string(),
            sync_preview: true,
            styles_dir: Some(styles_dir.clone()),
            auto_fetch: true,
            repo_url: Some(repo_tpl),
            allow_http: true,
            ..Default::default()
        };
        let mut live_pkg = DocxPackage::open(&in_path).unwrap();
        let live_err = apply_cite_switch_style(&mut live_pkg, &live_opts).unwrap_err();
        assert!(live_err.contains("non-public"), "{live_err}");
        assert!(!styles_dir.join("mock-ocean-climate.csl").exists());
        assert!(
            matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "SSRF guard must reject loopback URL before connecting"
        );

        // 2. When style is already installed locally, auto_fetch skips network fetch cleanly
        let fetched_csl = concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">"#,
            r#"<info><title>Mock Ocean Climate Journal</title><id>https://example.org/styles/mock-ocean-climate</id><category citation-format="numeric"/></info><citation><layout/></citation></style>"#,
        );
        fs::write(styles_dir.join("mock-ocean-climate.csl"), fetched_csl).unwrap();
        let rep = apply_cite_switch_style(&mut live_pkg, &live_opts).unwrap();
        assert!(rep.installed_in_zotero);
        assert!(rep.auto_fetched.is_none());
        assert_eq!(rep.slug, "mock-ocean-climate");
        assert!(rep.warnings.is_empty(), "{:?}", rep.warnings);
    }

    #[test]
    fn switch_style_uses_csl_102_engine_for_full_csl_and_falls_back_on_missing_parent() {
        let dir = temp_dir("csl102_switch");
        let styles_dir = dir.join("styles");
        fs::create_dir_all(&styles_dir).unwrap();

        let parent_csl = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>Custom Brackets</title>
    <id>http://www.zotero.org/styles/custom-brackets</id>
    <category citation-format="numeric"/>
  </info>
  <macro name="author">
    <names variable="author">
      <name name-as-sort-order="all" sort-separator=", " initialize-with=". "/>
    </names>
  </macro>
  <citation collapse="citation-number">
    <sort><key variable="citation-number"/></sort>
    <layout prefix="[REF-" suffix="]" delimiter=",">
      <text variable="citation-number"/>
    </layout>
  </citation>
  <bibliography>
    <layout suffix=".">
      <text variable="citation-number" prefix="[REF-" suffix="] "/>
      <text macro="author" suffix=". "/>
      <text variable="title"/>
    </layout>
  </bibliography>
</style>"#;
        fs::write(styles_dir.join("custom-brackets.csl"), parent_csl).unwrap();

        let dep_ok_csl = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" version="1.0" default-locale="en-GB">
  <info>
    <title>Custom Brackets Dependent</title>
    <id>http://www.zotero.org/styles/custom-brackets-dep</id>
    <link rel="independent-parent" href="http://www.zotero.org/styles/custom-brackets"/>
    <category citation-format="numeric"/>
  </info>
</style>"#;
        fs::write(styles_dir.join("custom-brackets-dep.csl"), dep_ok_csl).unwrap();

        let dep_missing_parent_csl = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" version="1.0" default-locale="en-US">
  <info>
    <title>Orphan Dependent</title>
    <id>http://www.zotero.org/styles/orphan-dep</id>
    <link rel="independent-parent" href="http://www.zotero.org/styles/nonexistent-parent"/>
    <category citation-format="numeric"/>
  </info>
</style>"#;
        fs::write(styles_dir.join("orphan-dep.csl"), dep_missing_parent_csl).unwrap();

        // 1. Installed dependent style loads parent from styles_dir and renders via csl-1.0.2
        let mut pkg = build_switch_style_fixture(true);
        let rep = apply_cite_switch_style(
            &mut pkg,
            &CiteSwitchStyleOptions {
                style: "custom-brackets-dep".to_string(),
                locale: None,
                sync_preview: true,
                with_bib: true,
                init_bib_after: None,
                styles_dir: Some(styles_dir.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep.engine.as_deref(), Some("csl-1.0.2"));
        assert!(rep.warnings.is_empty(), "{:?}", rep.warnings);
        let doc_xml = pkg.read_part_string("word/document.xml").unwrap();
        let idx = DocumentIndex::parse(&doc_xml).unwrap();
        assert_eq!(idx.fields[0].display_text, "[REF-1]");
        assert!(
            doc_xml.contains("[REF-1] Smith, A. Numerical Solver Study SMITH2022."),
            "{doc_xml}"
        );

        // 2. Dependent style whose parent is missing falls back cleanly to builtin with warning
        let rep_fb = apply_cite_switch_style(
            &mut pkg,
            &CiteSwitchStyleOptions {
                style: "orphan-dep".to_string(),
                locale: None,
                sync_preview: true,
                with_bib: true,
                init_bib_after: None,
                styles_dir: Some(styles_dir),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep_fb.engine.as_deref(), Some("builtin"));
        assert!(
            rep_fb
                .warnings
                .iter()
                .any(|w| w.contains("CSL 1.0.2 engine fallback")),
            "{:?}",
            rep_fb.warnings
        );
    }

    #[test]
    fn cite_bib_init_after_strips_sectpr_and_ppr_change() {
        let mut pkg = build_switch_style_fixture(false);
        let doc = pkg.read_part_string("word/document.xml").unwrap();
        let patched_doc = doc.replace(
            r#"<w:p w14:paraId="11111112"><w:r><w:t>References</w:t></w:r></w:p>"#,
            concat!(
                r#"<w:p w14:paraId="11111112">"#,
                r#"<w:pPr><w:pStyle w:val="BodyText"/><w:sectPr><w:pgSz w:w="11906"/></w:sectPr>"#,
                r#"<w:pPrChange w:id="42" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:pPr><w:pStyle w:val="Normal"/></w:pPr></w:pPrChange>"#,
                r#"</w:pPr><w:r><w:t>References</w:t></w:r></w:p>"#,
            ),
        );
        pkg.set_part_string("word/document.xml", &patched_doc);

        let rep = apply_cite_bib_init(&mut pkg, Some("p1"), None).unwrap();
        assert_eq!(rep.para_index, 2);

        let updated = pkg.read_part_string("word/document.xml").unwrap();
        verify_well_formed_xml(&updated).unwrap();
        let idx = DocumentIndex::parse(&updated).unwrap();
        assert!(idx.revision_stats.duplicate_rev_ids.is_empty());

        let anchor_p = idx.paragraphs[1].span.slice(&updated);
        assert!(anchor_p.contains("<w:sectPr>"));
        assert!(anchor_p.contains(r#"<w:pPrChange w:id="42""#));

        let bib_p = idx.paragraphs[2].span.slice(&updated);
        assert!(bib_p.contains(r#"w:val="BodyText""#), "{bib_p}");
        assert!(!bib_p.contains("<w:sectPr"), "{bib_p}");
        assert!(!bib_p.contains("<w:pPrChange"), "{bib_p}");
    }

    #[test]
    fn cite_bib_init_append_ignores_sectpr_change_and_inline_sectpr() {
        // 1. Trailing <w:sectPr> with <w:sectPrChange><w:sectPr> inserts before outer <w:sectPr>
        let mut pkg1 = build_switch_style_fixture(false);
        let doc1 = pkg1.read_part_string("word/document.xml").unwrap().replace(
            "<w:sectPr/>",
            r#"<w:sectPr><w:pgSz w:w="11906"/><w:sectPrChange w:id="9" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:sectPr><w:pgSz w:w="12240"/></w:sectPr></w:sectPrChange></w:sectPr>"#,
        );
        pkg1.set_part_string("word/document.xml", &doc1);
        let rep1 = apply_cite_bib_init(&mut pkg1, None, None).unwrap();
        assert_eq!(rep1.para_index, 2);
        let out1 = pkg1.read_part_string("word/document.xml").unwrap();
        verify_well_formed_xml(&out1).unwrap();
        let sect_start = out1.find(r#"<w:sectPr><w:pgSz w:w="11906""#).unwrap();
        let bib_start = out1.find("ZOTERO_BIBL").unwrap();
        assert!(bib_start < sect_start, "{out1}");

        // 2. Inline <w:pPr><w:sectPr> with no trailing body <w:sectPr> appends before </w:body>
        let mut pkg2 = build_switch_style_fixture(false);
        let doc2 = pkg2
            .read_part_string("word/document.xml")
            .unwrap()
            .replace(
                r#"<w:p w14:paraId="11111112"><w:r><w:t>References</w:t></w:r></w:p>"#,
                r#"<w:p w14:paraId="11111112"><w:pPr><w:sectPr><w:pgSz w:w="11906"/></w:sectPr></w:pPr><w:r><w:t>References</w:t></w:r></w:p>"#,
            )
            .replace("<w:sectPr/>", "");
        pkg2.set_part_string("word/document.xml", &doc2);
        let rep2 = apply_cite_bib_init(&mut pkg2, None, None).unwrap();
        assert_eq!(rep2.para_index, 2);
        let out2 = pkg2.read_part_string("word/document.xml").unwrap();
        verify_well_formed_xml(&out2).unwrap();
        let inline_sect_end = out2.find("</w:pPr>").unwrap();
        let bib2_start = out2.find("ZOTERO_BIBL").unwrap();
        assert!(bib2_start > inline_sect_end, "{out2}");
    }
}
