use std::path::Path;

use clap::ValueEnum;
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::Serialize;
use wordx_bridge::select_bridge;
use wordx_cite::{
    CitationKind, UnlinkScope, classify_instr, detect_citations, extract_zotero_metadata,
    unlink_citations, validate_citations,
};
use wordx_omml::{compile_latex_to_omml, extract_readable_math, lint_omml};
use wordx_pkg::{DocxPackage, SaveOptions, SaveReport};
use wordx_review::{
    BrokenHyperlink, LintProfile, lint_document, parse_comments, parse_comments_with_anchors,
    strip_comment_entries_from_content_types, strip_comment_entries_from_rels,
    strip_comments_from_document_xml, validate_hyperlinks,
};
use wordx_span::{DocumentIndex, ensure_track_revisions};

pub fn resolve_part_path(part: Option<&str>) -> String {
    match part.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("body") | Some("document") => "word/document.xml".to_string(),
        Some(s) if s.starts_with("word/") => s.to_string(),
        Some(s) if s.ends_with(".xml") => format!("word/{s}"),
        Some(s) => format!("word/{s}.xml"),
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ReadFormat {
    Md,
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReadView {
    Final,
    Original,
    Markup,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ProfileArg {
    General,
    Academic,
    Nature,
}

impl From<ProfileArg> for LintProfile {
    fn from(value: ProfileArg) -> Self {
        match value {
            ProfileArg::General => LintProfile::General,
            ProfileArg::Academic => LintProfile::Academic,
            ProfileArg::Nature => LintProfile::Nature,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CommitOptions {
    pub dry_run: bool,
    pub word_sync: bool,
    pub session_backup: bool,
}

/// Runs the Triple Pre-Write Gate (`DocumentIndex::parse` + `mc:Ignorable` +
/// `validate_citations`) and atomically saves `pkg` (with optional `--word-sync`).
pub fn commit_package(
    pkg: &mut DocxPackage,
    input: &Path,
    output: &Path,
    track_used: bool,
    opts: CommitOptions,
) -> Result<Option<SaveReport>, String> {
    if track_used && pkg.has_part("word/settings.xml") {
        let settings_xml = pkg
            .read_part_string("word/settings.xml")
            .map_err(|e| e.to_string())?;
        if let Some(updated_settings) =
            ensure_track_revisions(&settings_xml).map_err(|e| e.to_string())?
        {
            pkg.set_part_string("word/settings.xml", &updated_settings);
        }
    }

    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    if !idx.ignorable_ok {
        return Err(format!(
            "pre-write gate blocked save: missing mc:Ignorable namespaces {:?}",
            idx.missing_ignorable_prefixes
        ));
    }
    let cite_rep = validate_citations(&doc_xml, &idx);
    if !cite_rep.is_ok() {
        return Err(format!(
            "pre-write gate blocked save: {} corrupted citation field(s) (first: {})",
            cite_rep.errors.len(),
            cite_rep.errors[0].message
        ));
    }

    if opts.dry_run {
        return Ok(None);
    }

    let in_place = input == output;
    let bridge = if opts.word_sync && in_place {
        Some(select_bridge(true))
    } else {
        None
    };

    let was_open = if let Some(ref b) = bridge {
        b.save_and_close(output).map_err(|e| e.to_string())?
    } else {
        false
    };

    let rep = pkg
        .save_atomic(
            output,
            SaveOptions {
                session_backup: opts.session_backup && in_place,
                strip_quarantine: true,
            },
        )
        .map_err(|e| e.to_string())?;

    if was_open {
        if let Some(ref b) = bridge {
            b.reopen(output).map_err(|e| e.to_string())?;
        }
    }

    Ok(Some(rep))
}

/// Strips comment anchors/references from `word/document.xml` and removes
/// comment parts/relationships/overrides from `pkg`.
pub fn strip_comments_from_package(pkg: &mut DocxPackage) -> Result<usize, String> {
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let (updated_doc, stripped) =
        strip_comments_from_document_xml(&doc_xml).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated_doc);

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
        let new_ct = strip_comment_entries_from_content_types(&ct).map_err(|e| e.to_string())?;
        pkg.set_part_string("[Content_Types].xml", &new_ct);
    }

    Ok(stripped)
}

#[derive(Debug, Serialize)]
pub struct InspectReport {
    pub path: String,
    pub parts_count: usize,
    pub media_count: usize,
    pub headers_footers_count: usize,
    pub namespaces_count: usize,
    pub mc_ignorable_count: usize,
    pub ignorable_ok: bool,
    pub missing_ignorable_prefixes: Vec<String>,
    pub paragraphs: usize,
    pub tables: usize,
    pub drawings: usize,
    pub inline_omath: usize,
    pub display_omath_para: usize,
    pub revisions_ins: usize,
    pub revisions_del: usize,
    pub revision_max_id: u64,
    pub revision_authors: Vec<String>,
    pub comments_count: usize,
    pub citations_zotero_items: usize,
    pub citations_zotero_bibs: usize,
    pub citations_endnote: usize,
    pub citations_mendeley: usize,
    pub citations_noteexpress: usize,
    pub citations_valid: bool,
    pub citation_errors_count: usize,
}

pub fn build_inspect_report(path: &Path) -> Result<InspectReport, String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let parts = pkg.part_names();
    let media_count = parts.iter().filter(|p| p.starts_with("word/media/")).count();
    let headers_footers_count = parts
        .iter()
        .filter(|p| p.starts_with("word/header") || p.starts_with("word/footer"))
        .count();
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let cite_rep = validate_citations(&doc_xml, &idx);
    let comments_count = if pkg.has_part("word/comments.xml") {
        let cxml = pkg
            .read_part_string("word/comments.xml")
            .map_err(|e| e.to_string())?;
        parse_comments(&cxml).map(|c| c.len()).unwrap_or(0)
    } else {
        0
    };

    let inline_omath = idx.math_spans.iter().filter(|m| !m.is_display).count();
    let display_omath_para = idx.math_spans.iter().filter(|m| m.is_display).count();

    Ok(InspectReport {
        path: path.display().to_string(),
        parts_count: parts.len(),
        media_count,
        headers_footers_count,
        namespaces_count: idx.namespaces.len(),
        mc_ignorable_count: idx.mc_ignorable.len(),
        ignorable_ok: idx.ignorable_ok,
        missing_ignorable_prefixes: idx.missing_ignorable_prefixes.clone(),
        paragraphs: idx.paragraphs.len(),
        tables: idx.tables.len(),
        drawings: idx.drawing_count,
        inline_omath,
        display_omath_para,
        revisions_ins: idx.revision_stats.ins_count,
        revisions_del: idx.revision_stats.del_count,
        revision_max_id: idx.revision_stats.max_id,
        revision_authors: idx.revision_stats.authors.clone(),
        comments_count,
        citations_zotero_items: cite_rep.zotero_items,
        citations_zotero_bibs: cite_rep.zotero_bibs,
        citations_endnote: cite_rep.endnote_cites,
        citations_mendeley: cite_rep.mendeley_cites,
        citations_noteexpress: cite_rep.noteexpress_cites,
        citations_valid: cite_rep.is_ok(),
        citation_errors_count: cite_rep.errors.len(),
    })
}

pub fn cmd_inspect(path: &Path, json_out: bool) -> Result<(), String> {
    let report = build_inspect_report(path)?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        println!("File: {}", report.path);
        println!(
            "Package: {} parts ({} media, {} headers/footers) | Namespaces: {} (mc:Ignorable {} prefixes, ok={})",
            report.parts_count,
            report.media_count,
            report.headers_footers_count,
            report.namespaces_count,
            report.mc_ignorable_count,
            report.ignorable_ok
        );
        println!(
            "Structure: {} paragraphs, {} tables, {} drawings",
            report.paragraphs, report.tables, report.drawings
        );
        println!(
            "Math (OMML): {} inline <m:oMath>, {} display <m:oMathPara>",
            report.inline_omath, report.display_omath_para
        );
        println!(
            "Review: {} <w:ins>, {} <w:del> (max_id={}), {} comments",
            report.revisions_ins, report.revisions_del, report.revision_max_id, report.comments_count
        );
        println!(
            "Citations: Zotero={} item + {} bibl | EndNote={} | Mendeley={} | NoteExpress={} | valid={}",
            report.citations_zotero_items,
            report.citations_zotero_bibs,
            report.citations_endnote,
            report.citations_mendeley,
            report.citations_noteexpress,
            report.citations_valid
        );
    }
    Ok(())
}

pub fn cmd_read(
    path: &Path,
    range: Option<&str>,
    part: Option<&str>,
    format: ReadFormat,
    view: ReadView,
) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let part_path = resolve_part_path(part);
    let doc_xml = pkg
        .read_part_string(&part_path)
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;

    let (start_p, end_p) = parse_range(range, idx.paragraphs.len())?;

    #[derive(Serialize)]
    struct ParaView {
        index: usize,
        style: Option<String>,
        in_table: bool,
        text: String,
    }

    let mut out_items = Vec::new();
    for p in idx.paragraphs.iter().skip(start_p).take(end_p - start_p) {
        let p_xml = p.span.slice(&doc_xml);
        let rendered = render_paragraph_compact(p_xml, view);
        out_items.push(ParaView {
            index: p.index,
            style: p.style.clone(),
            in_table: p.in_table,
            text: rendered,
        });
    }

    match format {
        ReadFormat::Json => {
            println!(
                "{}",
                serde_json::to_string_pretty(&out_items).map_err(|e| e.to_string())?
            );
        }
        ReadFormat::Md => {
            for item in out_items {
                if item.text.trim().is_empty() {
                    continue;
                }
                let style_tag = item
                    .style
                    .as_deref()
                    .map(|s| format!(" ({s})"))
                    .unwrap_or_default();
                let tbl_tag = if item.in_table { " [tbl]" } else { "" };
                println!("[p{}{}{}] {}", item.index, style_tag, tbl_tag, item.text);
            }
        }
    }
    Ok(())
}

pub fn parse_range(range: Option<&str>, total: usize) -> Result<(usize, usize), String> {
    let Some(r) = range else {
        return Ok((0, total));
    };
    let clean = r.trim();
    if let Some((a, b)) = clean.split_once("..") {
        let start = a
            .trim()
            .trim_start_matches('p')
            .parse::<usize>()
            .map_err(|_| format!("invalid range start '{a}'"))?;
        let end = if b.trim().is_empty() {
            total
        } else {
            b.trim()
                .trim_start_matches('p')
                .parse::<usize>()
                .map_err(|_| format!("invalid range end '{b}'"))?
                .saturating_add(1)
        };
        Ok((start.min(total), end.min(total)))
    } else {
        let single = clean
            .trim_start_matches('p')
            .parse::<usize>()
            .map_err(|_| format!("invalid paragraph index '{clean}'"))?;
        let start = single.min(total);
        Ok((start, (single + 1).min(total)))
    }
}

pub fn render_paragraph_compact(para_xml: &str, view: ReadView) -> String {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut out = String::new();
    let mut ins_depth = 0usize;
    let mut del_depth = 0usize;
    let mut in_wt = false;
    let mut in_del_text = false;
    let mut in_instr = false;
    let mut in_drawing = false;

    let mut math_depth = 0usize;
    let mut math_start = 0usize;
    let mut math_is_display = false;

    let mut field_depth = 0usize;
    let mut field_instr = String::new();
    let mut field_disp = String::new();
    let mut field_after_sep = false;
    let mut run_fld_begin = false;
    let mut run_fld_sep = false;
    let mut run_fld_end = false;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let event = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(ev) => ev,
        };
        let ev_end = reader.buffer_position() as usize;

        match event {
            Event::Start(ref e) => {
                let qn = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if math_depth > 0 {
                    if qn == "m:oMath" || qn == "m:oMathPara" {
                        math_depth += 1;
                    }
                    continue;
                }
                match qn.as_str() {
                    "m:oMathPara" => {
                        math_depth = 1;
                        math_start = ev_start;
                        math_is_display = true;
                    }
                    "m:oMath" => {
                        math_depth = 1;
                        math_start = ev_start;
                        math_is_display = false;
                    }
                    "w:drawing" => in_drawing = true,
                    "w:ins" => {
                        ins_depth += 1;
                        if view == ReadView::Markup {
                            out.push_str("{+");
                        }
                    }
                    "w:del" => {
                        del_depth += 1;
                        if view == ReadView::Markup {
                            out.push_str("{-");
                        }
                    }
                    "w:r" => {
                        run_fld_begin = false;
                        run_fld_sep = false;
                        run_fld_end = false;
                    }
                    "w:t" => in_wt = true,
                    "w:delText" => in_del_text = true,
                    "w:instrText" => in_instr = true,
                    "w:fldChar" => {
                        for a in e.attributes().flatten() {
                            if a.key.as_ref() == b"w:fldCharType" {
                                match a.value.as_ref() {
                                    b"begin" => run_fld_begin = true,
                                    b"separate" => run_fld_sep = true,
                                    b"end" => run_fld_end = true,
                                    _ => {}
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if math_depth > 0 || in_drawing {
                    continue;
                }
                match e.name().as_ref() {
                    b"w:fldChar" => {
                        for a in e.attributes().flatten() {
                            if a.key.as_ref() == b"w:fldCharType" {
                                match a.value.as_ref() {
                                    b"begin" => run_fld_begin = true,
                                    b"separate" => run_fld_sep = true,
                                    b"end" => run_fld_end = true,
                                    _ => {}
                                }
                            }
                        }
                    }
                    b"w:tab" => out.push('\t'),
                    b"w:br" | b"w:cr" => out.push(' '),
                    _ => {}
                }
            }
            Event::Text(ref e) => {
                if math_depth > 0 || in_drawing {
                    continue;
                }
                let Ok(t) = e.unescape() else {
                    continue;
                };
                if in_instr && field_depth > 0 {
                    field_instr.push_str(&t);
                    continue;
                }
                let visible = match view {
                    ReadView::Final => del_depth == 0,
                    ReadView::Original => ins_depth == 0,
                    ReadView::Markup => true,
                };
                if !visible {
                    continue;
                }
                if (in_wt && del_depth == 0) || (in_del_text && del_depth > 0) {
                    if field_depth > 0 && field_after_sep {
                        field_disp.push_str(&t);
                    } else if field_depth == 0 {
                        out.push_str(&t);
                    }
                }
            }
            Event::End(ref e) => {
                let qn = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if math_depth > 0 {
                    if qn == "m:oMath" || qn == "m:oMathPara" {
                        math_depth -= 1;
                        if math_depth == 0 {
                            let visible = match view {
                                ReadView::Final => del_depth == 0,
                                ReadView::Original => ins_depth == 0,
                                ReadView::Markup => true,
                            };
                            if visible {
                                let frag = &para_xml[math_start..ev_end];
                                let latex = extract_readable_math(frag);
                                if math_is_display {
                                    out.push_str(&format!("$${latex}$$"));
                                } else {
                                    out.push_str(&format!("${latex}$"));
                                }
                            }
                        }
                    }
                    continue;
                }
                match qn.as_str() {
                    "w:drawing" => {
                        in_drawing = false;
                        out.push_str("[Figure]");
                    }
                    "w:t" => in_wt = false,
                    "w:delText" => in_del_text = false,
                    "w:instrText" => in_instr = false,
                    "w:r" => {
                        if run_fld_begin {
                            if field_depth == 0 {
                                field_instr.clear();
                                field_disp.clear();
                                field_after_sep = false;
                            }
                            field_depth += 1;
                        } else if run_fld_sep && field_depth == 1 {
                            field_after_sep = true;
                        } else if run_fld_end && field_depth > 0 {
                            field_depth -= 1;
                            if field_depth == 0 {
                                let kind = classify_instr(&field_instr);
                                let marker = match kind {
                                    CitationKind::ZoteroItem => {
                                        let (_, keys) = extract_zotero_metadata(&field_instr);
                                        if keys.is_empty() {
                                            format!("[@zot|{}]", field_disp.trim())
                                        } else {
                                            format!("[@zot:{}|{}]", keys.join(","), field_disp.trim())
                                        }
                                    }
                                    CitationKind::ZoteroBibl => "[@zot:BIBLIOGRAPHY]".to_string(),
                                    CitationKind::EndNoteCite => format!("[@en|{}]", field_disp.trim()),
                                    CitationKind::EndNoteReflist => "[@en:BIBLIOGRAPHY]".to_string(),
                                    CitationKind::MendeleyLegacy | CitationKind::MendeleySdt => {
                                        format!("[@mendeley|{}]", field_disp.trim())
                                    }
                                    CitationKind::NoteExpressRef => format!("[@ne|{}]", field_disp.trim()),
                                    CitationKind::NoteExpressBib => "[@ne:BIBLIOGRAPHY]".to_string(),
                                    CitationKind::WordBuiltIn => format!("[@cite|{}]", field_disp.trim()),
                                    CitationKind::OtherField => field_disp.clone(),
                                };
                                out.push_str(&marker);
                            }
                        }
                    }
                    "w:ins" => {
                        if view == ReadView::Markup {
                            out.push_str("+}");
                        }
                        ins_depth = ins_depth.saturating_sub(1);
                    }
                    "w:del" => {
                        if view == ReadView::Markup {
                            out.push_str("-}");
                        }
                        del_depth = del_depth.saturating_sub(1);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    out
}

#[derive(Debug, Serialize)]
pub struct ValidateOut {
    pub ok: bool,
    pub ignorable_ok: bool,
    pub missing_ignorable_prefixes: Vec<String>,
    pub citation_report: wordx_cite::CitationValidationReport,
    pub broken_hyperlinks: Vec<BrokenHyperlink>,
    pub part_errors: Vec<String>,
}

fn check_xml_well_formed(xml: &str) -> Result<(), String> {
    let mut reader = Reader::from_str(xml);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => return Ok(()),
            Ok(_) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
}

pub fn build_validate_report(path: &Path) -> Result<ValidateOut, String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let cite_rep = validate_citations(&doc_xml, &idx);

    let broken_hyperlinks = if pkg.has_part("word/_rels/document.xml.rels") {
        let rels_xml = pkg
            .read_part_string("word/_rels/document.xml.rels")
            .map_err(|e| e.to_string())?;
        validate_hyperlinks(&doc_xml, &rels_xml)
    } else {
        Vec::new()
    };

    let mut part_errors = Vec::new();
    for part_name in pkg.part_names() {
        let is_indexable = (part_name.starts_with("word/header")
            || part_name.starts_with("word/footer"))
            && part_name.ends_with(".xml")
            || matches!(
                part_name.as_str(),
                "word/footnotes.xml" | "word/endnotes.xml" | "word/comments.xml"
            );
        let is_other_xml = matches!(
            part_name.as_str(),
            "word/commentsExtended.xml" | "word/commentsIds.xml" | "word/styles.xml"
        );
        if is_indexable {
            match pkg.read_part_string(&part_name) {
                Ok(xml) => match DocumentIndex::parse(&xml) {
                    Ok(p_idx) => {
                        if !p_idx.ignorable_ok {
                            part_errors.push(format!(
                                "{part_name}: missing mc:Ignorable prefixes {:?}",
                                p_idx.missing_ignorable_prefixes
                            ));
                        }
                    }
                    Err(e) => part_errors.push(format!("{part_name}: XML/index error: {e}")),
                },
                Err(e) => part_errors.push(format!("{part_name}: unreadable UTF-8/ZIP part: {e}")),
            }
        } else if is_other_xml {
            match pkg.read_part_string(&part_name) {
                Ok(xml) => {
                    if let Err(e) = check_xml_well_formed(&xml) {
                        part_errors.push(format!("{part_name}: XML error: {e}"));
                    }
                }
                Err(e) => part_errors.push(format!("{part_name}: unreadable UTF-8/ZIP part: {e}")),
            }
        }
    }

    let ok = idx.ignorable_ok
        && cite_rep.is_ok()
        && broken_hyperlinks.is_empty()
        && part_errors.is_empty();
    Ok(ValidateOut {
        ok,
        ignorable_ok: idx.ignorable_ok,
        missing_ignorable_prefixes: idx.missing_ignorable_prefixes.clone(),
        citation_report: cite_rep,
        broken_hyperlinks,
        part_errors,
    })
}

pub fn cmd_validate(path: &Path, json_out: bool) -> Result<(), String> {
    let out = build_validate_report(path)?;
    let ok = out.ok;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
    } else if ok {
        println!(
            "[OK] XML well-formed across all checked parts, mc:Ignorable namespaces intact, hyperlinks valid, citations valid (Zotero={}, EndNote={}, Mendeley={}, NoteExpress={}).",
            out.citation_report.zotero_items,
            out.citation_report.endnote_cites,
            out.citation_report.mendeley_cites,
            out.citation_report.noteexpress_cites
        );
    } else {
        eprintln!("[FAILED] Validation failed:");
        if !out.ignorable_ok {
            eprintln!(
                "  - Missing mc:Ignorable namespaces: {:?}",
                out.missing_ignorable_prefixes
            );
        }
        for e in &out.citation_report.errors {
            eprintln!(
                "  - Citation field {} ({:?}): {} | {}",
                e.field_index, e.kind, e.message, e.snippet
            );
        }
        for h in &out.broken_hyperlinks {
            let loc = h
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            eprintln!(
                "  - Broken hyperlink #{} ({loc}, rId='{}', text='{}'): {}",
                h.index, h.r_id, h.text, h.reason
            );
        }
        for err in &out.part_errors {
            eprintln!("  - Part error: {err}");
        }
    }

    if ok {
        Ok(())
    } else {
        Err("document validation failed".to_string())
    }
}

pub fn cmd_lint(path: &Path, profile: LintProfile, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let issues = lint_document(&doc_xml, &idx, profile);

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&issues).map_err(|e| e.to_string())?
        );
    } else if issues.is_empty() {
        println!("[OK] No lint issues found under {:?} profile.", profile);
    } else {
        println!("Found {} lint issue(s) under {:?} profile:", issues.len(), profile);
        for issue in &issues {
            let loc = issue
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            println!(
                "  [{:?}] {} ({loc}): {} | {}",
                issue.severity, issue.code, issue.message, issue.snippet
            );
        }
    }
    Ok(())
}

pub fn cmd_comments_list(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let items = if pkg.has_part("word/comments.xml") {
        let xml = pkg
            .read_part_string("word/comments.xml")
            .map_err(|e| e.to_string())?;
        let doc_xml = pkg
            .read_part_string("word/document.xml")
            .map_err(|e| e.to_string())?;
        parse_comments_with_anchors(&xml, &doc_xml).map_err(|e| e.to_string())?
    } else {
        Vec::new()
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&items).map_err(|e| e.to_string())?
        );
    } else if items.is_empty() {
        println!("No comments found.");
    } else {
        for c in items {
            let loc = c
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            let anchor_preview = c
                .anchored_text
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|s| format!(" | anchor: \"{s}\""))
                .unwrap_or_default();
            println!(
                "[#{} | {} | {} | {}{}] {}",
                c.id, loc, c.author, c.date, anchor_preview, c.text
            );
        }
    }
    Ok(())
}

pub fn cmd_cite_list(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
    let cites = detect_citations(&doc_xml, &idx);

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&cites).map_err(|e| e.to_string())?
        );
    } else {
        println!("Detected {} citation/bibliography entries:", cites.len());
        for c in cites {
            let p = c
                .para_idx
                .map(|i| format!("p{i}"))
                .unwrap_or_else(|| "p?".to_string());
            println!("  {p}: {}", c.compact_marker());
        }
    }
    Ok(())
}

pub fn parse_unlink_scope(kinds_raw: &str) -> Result<UnlinkScope, String> {
    match kinds_raw.trim().to_ascii_lowercase().as_str() {
        "all" => Ok(UnlinkScope::All),
        "zotero" => Ok(UnlinkScope::Zotero),
        "endnote" => Ok(UnlinkScope::EndNote),
        "mendeley" => Ok(UnlinkScope::Mendeley),
        "noteexpress" => Ok(UnlinkScope::NoteExpress),
        other => Err(format!(
            "unsupported unlink scope '{other}'; expected all|zotero|endnote|mendeley|noteexpress"
        )),
    }
}

pub fn cmd_cite_unlink(
    input: &Path,
    output: &Path,
    kinds_raw: &str,
    commit: CommitOptions,
) -> Result<(), String> {
    let scope = parse_unlink_scope(kinds_raw)?;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let doc_xml = pkg
        .read_part_string("word/document.xml")
        .map_err(|e| e.to_string())?;
    let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;

    let (updated_xml, rep) = unlink_citations(&doc_xml, &idx, scope).map_err(|e| e.to_string())?;
    pkg.set_part_string("word/document.xml", &updated_xml);

    if let Some(save_rep) = commit_package(&mut pkg, input, output, false, commit)? {
        println!(
            "[OK] Unlinked {} field(s) + {} SDT control(s) -> {} (raw-copied {} untouched entries, rewrote {})",
            rep.fields_unlinked,
            rep.sdt_unlinked,
            save_rep.destination.display(),
            save_rep.raw_copied_entries,
            save_rep.rewritten_entries
        );
    } else {
        println!(
            "[DRY-RUN] Would unlink {} field(s) + {} SDT control(s).",
            rep.fields_unlinked, rep.sdt_unlinked
        );
    }
    Ok(())
}

pub fn cmd_math_render(latex: &str, display: bool) -> Result<(), String> {
    let omml = compile_latex_to_omml(latex, display).map_err(|e| e.to_string())?;
    let issues = lint_omml(&omml);
    if !issues.is_empty() {
        return Err(format!("generated OMML failed lint: {}", issues[0].message));
    }
    println!("{omml}");
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct LocateReport {
    pub para_index: Option<usize>,
    pub query: String,
    pub page: Option<i32>,
    pub line: Option<i32>,
}

pub fn cmd_locate(
    path: &Path,
    query: Option<&str>,
    para: Option<&str>,
    json_out: bool,
) -> Result<(), String> {
    let (para_index, resolved_query) = match (query, para) {
        (Some(q), p) => {
            if q.trim().is_empty() {
                return Err("--query cannot be empty".to_string());
            }
            let pidx = p
                .map(|raw| raw.trim().trim_start_matches('p').parse::<usize>())
                .transpose()
                .map_err(|_| "invalid --para index".to_string())?;
            (pidx, q.to_string())
        }
        (None, Some(p)) => {
            let pidx = p
                .trim()
                .trim_start_matches('p')
                .parse::<usize>()
                .map_err(|_| format!("invalid --para '{p}' (expected e.g. p18)"))?;
            let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
            let doc_xml = pkg
                .read_part_string("word/document.xml")
                .map_err(|e| e.to_string())?;
            let idx = DocumentIndex::parse(&doc_xml).map_err(|e| e.to_string())?;
            let para_span = idx
                .paragraphs
                .get(pidx)
                .ok_or_else(|| format!("paragraph p{pidx} out of range"))?;
            let rendered = render_paragraph_compact(para_span.span.slice(&doc_xml), ReadView::Final);
            let snippet: String = rendered.trim().chars().take(48).collect();
            if snippet.is_empty() {
                return Err(format!("paragraph p{pidx} has no visible text to locate"));
            }
            (Some(pidx), snippet)
        }
        (None, None) => {
            return Err("must specify either --query <text> or --para <pN>".to_string());
        }
    };

    let bridge = select_bridge(true);
    let res = bridge
        .locate_phrase(path, &resolved_query)
        .map_err(|e| e.to_string())?;
    let rep = LocateReport {
        para_index,
        query: resolved_query,
        page: res.map(|r| r.page),
        line: res.map(|r| r.line),
    };
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else if let (Some(page), Some(line)) = (rep.page, rep.line) {
        println!("Page {}, Line {} (query: \"{}\")", page, line, rep.query);
    } else {
        println!("Phrase not found in Word document (query: \"{}\").", rep.query);
    }
    Ok(())
}
