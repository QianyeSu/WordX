use std::collections::HashSet;

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, RunBuilder, escape_xml_text, verify_well_formed_xml,
};

use crate::CiteError;
use crate::backend::generate_citation_id;
use crate::bib_sync::{
    build_field_xml_from_payload, contains_revision_tag, extract_field_run_style,
    format_author_year_items, update_payload_properties,
};
use crate::custom_props::{
    chunk_zotero_pref, ensure_zotero_prefs, mark_zotero_has_bibliography, parse_zotero_pref_xml,
    render_property_elements,
};
use crate::detect::{CitationKind, classify_instr, extract_zotero_json_slice};
use crate::endnote::{EndNoteFieldData, parse_endnote_en_cite_field};

/// Record of corrupted RTF JSON escape sequences sanitized in a Zotero citation field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairedRtfEscape {
    pub part: String,
    pub field_index: usize,
    pub para_idx: Option<usize>,
    pub citation_id: Option<String>,
    pub fixed_sequences: usize,
}

/// Record of a colliding or missing `citationID` reassigned to a unique ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReassignedCitationId {
    pub part: String,
    pub field_index: usize,
    pub para_idx: Option<usize>,
    pub old_id: String,
    pub new_id: String,
}

/// Record of an empty or desynced citation display run reconciled from CSL JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedDisplayRun {
    pub part: String,
    pub field_index: usize,
    pub para_idx: Option<usize>,
    pub citation_id: Option<String>,
    pub before: String,
    pub after: String,
    pub source: String,
}

/// Record of a repaired unbalanced or unseparated EndNote `ADDIN EN.CITE` field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairedEndNoteField {
    pub part: String,
    pub field_index: usize,
    pub para_idx: Option<usize>,
    pub kind: String,
    pub display_text: String,
}

/// Summary of `ZOTERO_PREF_*` chunk and `hasBibliography` repairs in `docProps/custom.xml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairedZoteroPrefs {
    pub custom_xml_created: bool,
    pub rechunked: bool,
    pub old_chunk_count: usize,
    pub new_chunk_count: usize,
    pub has_bibliography_updated: Option<(bool, bool)>,
}

/// Complete report returned by `repair_citations_in_parts`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CiteRepairReport {
    pub parts_scanned: Vec<String>,
    pub parts_modified: Vec<String>,
    pub rtf_escapes_repaired: Vec<RepairedRtfEscape>,
    pub citation_ids_reassigned: Vec<ReassignedCitationId>,
    pub display_runs_normalized: Vec<NormalizedDisplayRun>,
    #[serde(default)]
    pub endnote_fields_repaired: Vec<RepairedEndNoteField>,
    pub prefs_repaired: Option<RepairedZoteroPrefs>,
    pub warnings: Vec<String>,
    pub repairs_applied: usize,
}

/// Full repair output including modified part XML strings and optional `docProps/custom.xml`.
#[derive(Debug, Clone)]
pub struct CiteRepairResult {
    pub updated_parts: Vec<(String, String)>,
    pub updated_custom_xml: Option<String>,
    pub custom_xml_created: bool,
    pub report: CiteRepairReport,
}

struct ParsedZoteroField {
    part_idx: usize,
    field_index: usize,
    para_idx: Option<usize>,
    begin_run_span: ByteSpan,
    separate_run_span: Option<ByteSpan>,
    end_run_span: Option<ByteSpan>,
    full_span: ByteSpan,
    display_text: String,
    raw_json: String,
    sanitized_json: String,
    rtf_fixed_count: usize,
    payload: Value,
    citation_id: Option<String>,
}

/// Surgically repairs corrupted Zotero RTF JSON escapes, colliding `citationID`s,
/// empty/desynced display runs, and malformed/unindexed/oversized `ZOTERO_PREF_*`
/// chunks + `hasBibliography` without re-serializing already valid citations.
pub fn repair_citations_in_parts(
    parts: &[(&str, &str)],
    custom_xml: Option<&str>,
) -> Result<CiteRepairResult, CiteError> {
    let mut report = CiteRepairReport::default();
    let mut part_outputs: Vec<String> = parts.iter().map(|&(_, xml)| xml.to_string()).collect();
    let mut part_patches: Vec<PatchSet> = (0..parts.len()).map(|_| PatchSet::new()).collect();

    let mut has_zotero_fields = false;
    let mut has_bib_field = false;
    let mut zotero_fields: Vec<ParsedZoteroField> = Vec::new();
    let mut used_ids: HashSet<String> = HashSet::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    for (part_idx, &(part_name, xml)) in parts.iter().enumerate() {
        report.parts_scanned.push(part_name.to_string());
        let index = DocumentIndex::parse(xml)?;

        for field in &index.fields {
            let kind = classify_instr(&field.instr_text);
            if kind == CitationKind::ZoteroBibl {
                has_zotero_fields = true;
                has_bib_field = true;
                continue;
            }
            if kind == CitationKind::EndNoteCite {
                repair_endnote_field_if_needed(
                    part_name,
                    xml,
                    &index,
                    field,
                    &mut part_patches[part_idx],
                    &mut report.endnote_fields_repaired,
                    &mut report.warnings,
                );
                continue;
            }
            if kind != CitationKind::ZoteroItem {
                continue;
            }
            has_zotero_fields = true;
            if !field.balanced {
                report.warnings.push(format!(
                    "{}: field {} is unbalanced (<w:fldChar end/> missing); skipped automatic repair",
                    part_name, field.index
                ));
                continue;
            }

            let Some(raw_json) = extract_zotero_json_slice(&field.instr_text) else {
                report.warnings.push(format!(
                    "{}: Zotero field {} missing JSON payload; skipped",
                    part_name, field.index
                ));
                continue;
            };

            let (sanitized_json, rtf_fixed_count) = sanitize_zotero_json_rtf_escapes(raw_json);
            let payload: Value = match serde_json::from_str(&sanitized_json) {
                Ok(v) => v,
                Err(err) => {
                    report.warnings.push(format!(
                        "{}: Zotero field {} JSON unparseable even after escape sanitization ({err}); skipped",
                        part_name, field.index
                    ));
                    continue;
                }
            };

            let citation_id = payload
                .get("citationID")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(ref cid) = citation_id {
                used_ids.insert(cid.clone());
            }

            zotero_fields.push(ParsedZoteroField {
                part_idx,
                field_index: field.index,
                para_idx: field.para_idx,
                begin_run_span: field.begin_run_span,
                separate_run_span: field.separate_run_span,
                end_run_span: field.end_run_span,
                full_span: field.full_span,
                display_text: field.display_text.clone(),
                raw_json: raw_json.to_string(),
                sanitized_json,
                rtf_fixed_count,
                payload,
                citation_id,
            });
        }
    }

    for mut pf in zotero_fields {
        let part_name = parts[pf.part_idx].0;
        let xml = parts[pf.part_idx].1;

        let mut need_id_reassign = false;
        let old_id = pf.citation_id.clone().unwrap_or_default();
        if old_id.is_empty() || seen_ids.contains(&old_id) {
            need_id_reassign = true;
        } else {
            seen_ids.insert(old_id.clone());
        }

        let new_id = if need_id_reassign {
            let mut candidate = generate_citation_id();
            while used_ids.contains(&candidate) {
                candidate = generate_citation_id();
            }
            used_ids.insert(candidate.clone());
            seen_ids.insert(candidate.clone());
            if let Some(obj) = pf.payload.as_object_mut() {
                obj.insert("citationID".to_string(), json!(candidate));
            }
            Some(candidate)
        } else {
            None
        };

        let (target_display_opt, display_source, props_need_backfill) =
            resolve_display_normalization(&pf.payload, &pf.display_text);

        let rtf_changed = pf.rtf_fixed_count > 0 && pf.sanitized_json != pf.raw_json;
        if !rtf_changed && !need_id_reassign && target_display_opt.is_none() {
            // Citation is already 100% valid — leave bytes untouched!
            continue;
        }

        let field_slice = pf.full_span.slice(xml);
        let run_style = extract_field_run_style(field_slice);
        let superscript = payload_wants_superscript(&pf.payload, field_slice);

        // If we had to backfill plainCitation from citationItems, or reassign citationID,
        // serialize payload; if ONLY RTF escapes changed, preserve raw JSON key ordering verbatim.
        if props_need_backfill {
            if let Some(ref target_disp) = target_display_opt {
                update_payload_properties(&mut pf.payload, target_disp, superscript);
            }
        }

        let mut patched_this_field = false;

        if props_need_backfill || pf.separate_run_span.is_none() {
            if contains_revision_tag(field_slice) {
                report.warnings.push(format!(
                    "{}: field {} overlaps Track Changes; skipped structural field rebuild",
                    part_name, pf.field_index
                ));
                continue;
            }
            let final_disp = target_display_opt
                .clone()
                .unwrap_or_else(|| pf.display_text.clone());
            let rebuilt =
                build_field_xml_from_payload(&pf.payload, &final_disp, superscript, &run_style)?;
            part_patches[pf.part_idx].replace(pf.full_span, rebuilt);
            patched_this_field = true;
        } else {
            let sep_span = pf.separate_run_span.expect("checked Some above");
            let end_span = pf.end_run_span.expect("balanced field has end_run_span");

            if rtf_changed || need_id_reassign {
                let instr_span = ByteSpan {
                    start: pf.begin_run_span.end,
                    end: sep_span.start,
                };
                let instr_slice = instr_span.slice(xml);
                if contains_revision_tag(instr_slice) {
                    report.warnings.push(format!(
                        "{}: field {} instruction runs overlap Track Changes; skipped instruction rewrite",
                        part_name, pf.field_index
                    ));
                } else {
                    let json_out = if need_id_reassign {
                        serde_json::to_string(&pf.payload)?
                    } else {
                        pf.sanitized_json.clone()
                    };
                    let full_instr = format!(" ADDIN ZOTERO_ITEM CSL_CITATION {json_out} ");
                    let instr_xml = build_chunked_instr_runs(&full_instr, &run_style);
                    part_patches[pf.part_idx].replace(instr_span, instr_xml);
                    patched_this_field = true;
                }
            }

            if let Some(ref target_disp) = target_display_opt {
                let disp_span = ByteSpan {
                    start: sep_span.end,
                    end: end_span.start,
                };
                let disp_slice = disp_span.slice(xml);
                if contains_revision_tag(disp_slice) {
                    report.warnings.push(format!(
                        "{}: field {} display runs overlap Track Changes; skipped display normalization",
                        part_name, pf.field_index
                    ));
                } else {
                    let disp_style = if disp_slice.contains("<w:rPr") {
                        extract_field_run_style(disp_slice)
                    } else {
                        run_style.clone()
                    };
                    let disp_run = RunBuilder::from_style(target_disp, &disp_style)
                        .superscript(superscript)
                        .build_xml();
                    part_patches[pf.part_idx].replace(disp_span, disp_run);
                    patched_this_field = true;
                }
            }
        }

        if !patched_this_field {
            continue;
        }

        let effective_cid = new_id.clone().or_else(|| pf.citation_id.clone());
        if rtf_changed {
            report.rtf_escapes_repaired.push(RepairedRtfEscape {
                part: part_name.to_string(),
                field_index: pf.field_index,
                para_idx: pf.para_idx,
                citation_id: effective_cid.clone(),
                fixed_sequences: pf.rtf_fixed_count,
            });
        }
        if let Some(reassigned) = new_id {
            report.citation_ids_reassigned.push(ReassignedCitationId {
                part: part_name.to_string(),
                field_index: pf.field_index,
                para_idx: pf.para_idx,
                old_id,
                new_id: reassigned,
            });
        }
        if let Some(target_disp) = target_display_opt {
            report.display_runs_normalized.push(NormalizedDisplayRun {
                part: part_name.to_string(),
                field_index: pf.field_index,
                para_idx: pf.para_idx,
                citation_id: effective_cid,
                before: pf.display_text,
                after: target_disp,
                source: display_source,
            });
        }
    }

    for (idx, patches) in part_patches.into_iter().enumerate() {
        if !patches.is_empty() {
            let updated = patches.apply(parts[idx].1)?;
            verify_well_formed_xml(&updated)?;
            part_outputs[idx] = updated;
            report.parts_modified.push(parts[idx].0.to_string());
        }
    }

    let (updated_custom_xml, custom_xml_created, prefs_repaired) = repair_zotero_prefs(
        custom_xml,
        has_zotero_fields,
        has_bib_field,
        &mut report.warnings,
    )?;
    report.prefs_repaired = prefs_repaired;

    let updated_parts: Vec<(String, String)> = parts
        .iter()
        .enumerate()
        .filter(|(idx, _)| report.parts_modified.iter().any(|m| m == parts[*idx].0))
        .map(|(idx, &(name, _))| (name.to_string(), part_outputs[idx].clone()))
        .collect();

    report.repairs_applied = report.rtf_escapes_repaired.len()
        + report.citation_ids_reassigned.len()
        + report.display_runs_normalized.len()
        + report.endnote_fields_repaired.len()
        + usize::from(report.prefs_repaired.is_some());

    Ok(CiteRepairResult {
        updated_parts,
        updated_custom_xml,
        custom_xml_created,
        report,
    })
}

/// Sanitizes unescaped RTF control backslashes (such as `\super`, `\nosupersub`,
/// `\i`, `\scaps`, `\ul`) inside JSON string literals without double-escaping
/// already valid `\\super` sequences.
pub fn sanitize_zotero_json_rtf_escapes(raw: &str) -> (String, usize) {
    let mut out = String::with_capacity(raw.len() + 16);
    let mut fixed = 0usize;
    let mut in_string = false;
    let mut i = 0usize;
    let bytes = raw.as_bytes();

    while i < raw.len() {
        let ch = raw[i..].chars().next().expect("valid utf8 boundary");
        let ch_len = ch.len_utf8();

        if !in_string {
            out.push(ch);
            if ch == '"' {
                in_string = true;
            }
            i += ch_len;
            continue;
        }

        if ch == '"' {
            out.push('"');
            in_string = false;
            i += 1;
            continue;
        }

        if ch == '\\' {
            if i + 1 >= raw.len() {
                out.push_str(r"\\");
                fixed += 1;
                i += 1;
                continue;
            }
            let next = raw[i + 1..].chars().next().expect("valid utf8 boundary");
            let next_len = next.len_utf8();
            let rest_from_next = &raw[i + 1..];

            let valid_json_escape = match next {
                '\\' | '"' | '/' | 'b' | 'f' | 'r' | 't' => true,
                'n' => !rest_from_next.starts_with("nosupersub"),
                'u' => {
                    bytes.len() >= i + 6
                        && bytes[i + 2..i + 6].iter().all(|b| b.is_ascii_hexdigit())
                }
                _ => false,
            };

            if valid_json_escape {
                out.push('\\');
                out.push(next);
                i += 1 + next_len;
            } else {
                // Broken single-backslash escape (e.g. \super, \nosupersub, \i, \ul) -> \\
                out.push_str(r"\\");
                fixed += 1;
                i += 1;
            }
            continue;
        }

        out.push(ch);
        i += ch_len;
    }

    (out, fixed)
}

fn build_chunked_instr_runs(full_instr: &str, style: &wordx_span::RunStyle) -> String {
    let field_rpr = RunBuilder::from_style("", style).build_rpr_xml();
    let chars: Vec<char> = full_instr.chars().collect();
    let mut instr_runs = String::new();
    for chunk in chars.chunks(512) {
        let s: String = chunk.iter().collect();
        let escaped = escape_xml_text(&s);
        let space_attr = if s.starts_with(' ') || s.ends_with(' ') {
            r#" xml:space="preserve""#
        } else {
            ""
        };
        instr_runs.push_str(&format!(
            "<w:r>{field_rpr}<w:instrText{space_attr}>{escaped}</w:instrText></w:r>"
        ));
    }
    instr_runs
}

fn payload_wants_superscript(payload: &Value, field_slice: &str) -> bool {
    let fmt = payload
        .get("properties")
        .and_then(|p| p.get("formattedCitation"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    fmt.contains(r"\super") || field_slice.contains(r#"w:val="superscript""#)
}

fn resolve_display_normalization(
    payload: &Value,
    current_display: &str,
) -> (Option<String>, String, bool) {
    let plain = payload
        .get("properties")
        .and_then(|p| p.get("plainCitation"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(plain_str) = plain {
        if current_display.trim().is_empty() || current_display.trim() != plain_str {
            return (
                Some(plain_str.to_string()),
                "plainCitation".to_string(),
                false,
            );
        }
        return (None, String::new(), false);
    }

    if !current_display.trim().is_empty() {
        return (None, String::new(), false);
    }

    let formatted_stripped = payload
        .get("properties")
        .and_then(|p| p.get("formattedCitation"))
        .and_then(|v| v.as_str())
        .map(strip_rtf_to_plain)
        .filter(|s| !s.trim().is_empty());

    if let Some(fmt_disp) = formatted_stripped {
        return (Some(fmt_disp), "formattedCitation".to_string(), true);
    }

    if let Some(items) = payload.get("citationItems").and_then(|v| v.as_array()) {
        if !items.is_empty() {
            let derived = format_author_year_items(items);
            return (Some(derived), "citationItems".to_string(), true);
        }
    }

    (Some("[Citation]".to_string()), "fallback".to_string(), true)
}

fn strip_rtf_to_plain(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        match chars[i] {
            '{' | '}' => {
                i += 1;
            }
            '\\' => {
                if i + 1 < chars.len() && matches!(chars[i + 1], '{' | '}' | '\\') {
                    out.push(chars[i + 1]);
                    i += 2;
                } else {
                    i += 1;
                    while i < chars.len() && chars[i].is_ascii_alphanumeric() {
                        i += 1;
                    }
                    if i < chars.len() && chars[i] == ' ' {
                        i += 1;
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.trim().to_string()
}

struct PrefPropChunk {
    raw_name: String,
    parsed_index: Option<usize>,
    doc_order: usize,
    span: ByteSpan,
    value: String,
}

fn collect_all_zotero_pref_props(xml: &str) -> Result<(Vec<PrefPropChunk>, i64), CiteError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut out = Vec::new();
    let mut max_other_pid = 1i64;
    let mut doc_order = 0usize;
    let mut active: Option<(String, Option<usize>, i64, usize, String)> = None;
    let mut in_lpwstr = false;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| wordx_span::SpanError::XmlParse {
                offset: ev_start,
                detail: e.to_string(),
            })?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.local_name().as_ref() == "property" => {
                let mut pid = 0i64;
                let mut name_str = None;
                for attr in e.attributes().flatten() {
                    let val = attr.value.as_ref();
                    match attr.key.as_ref() {
                        "pid" => {
                            if let Ok(p) = val.parse::<i64>() {
                                pid = p;
                            }
                        }
                        "name" => name_str = Some(val.to_string()),
                        _ => {}
                    }
                }
                let is_zotero_pref = name_str
                    .as_deref()
                    .is_some_and(|n| n == "ZOTERO_PREF" || n.starts_with("ZOTERO_PREF_"));
                if is_zotero_pref {
                    let raw_name = name_str.unwrap_or_default();
                    let parsed_idx = raw_name
                        .strip_prefix("ZOTERO_PREF_")
                        .and_then(|s| s.parse::<usize>().ok());
                    active = Some((raw_name, parsed_idx, pid, ev_start, String::new()));
                } else {
                    max_other_pid = max_other_pid.max(pid);
                }
            }
            Event::Empty(ref e) if e.local_name().as_ref() == "property" => {
                let mut pid = 0i64;
                let mut name_str = None;
                for attr in e.attributes().flatten() {
                    let val = attr.value.as_ref();
                    match attr.key.as_ref() {
                        "pid" => {
                            if let Ok(p) = val.parse::<i64>() {
                                pid = p;
                            }
                        }
                        "name" => name_str = Some(val.to_string()),
                        _ => {}
                    }
                }
                let is_zotero_pref = name_str
                    .as_deref()
                    .is_some_and(|n| n == "ZOTERO_PREF" || n.starts_with("ZOTERO_PREF_"));
                if is_zotero_pref {
                    let raw_name = name_str.unwrap_or_default();
                    let parsed_idx = raw_name
                        .strip_prefix("ZOTERO_PREF_")
                        .and_then(|s| s.parse::<usize>().ok());
                    out.push(PrefPropChunk {
                        raw_name,
                        parsed_index: parsed_idx,
                        doc_order,
                        span: ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        value: String::new(),
                    });
                    doc_order += 1;
                } else {
                    max_other_pid = max_other_pid.max(pid);
                }
            }
            Event::Start(ref e) if active.is_some() && e.local_name().as_ref() == "lpwstr" => {
                in_lpwstr = true;
            }
            Event::Text(ref e) if in_lpwstr => {
                if let Some((_, _, _, _, ref mut buf)) = active {
                    buf.push_str(&e.xml10_content());
                }
            }
            Event::GeneralRef(ref e) if in_lpwstr => {
                if let Some((_, _, _, _, ref mut buf)) = active {
                    if let Ok(t) = wordx_span::decode_general_ref(e) {
                        buf.push_str(&t);
                    }
                }
            }
            Event::End(ref e) if e.local_name().as_ref() == "lpwstr" => {
                in_lpwstr = false;
            }
            Event::End(ref e) if e.local_name().as_ref() == "property" => {
                if let Some((raw_name, parsed_idx, _pid, start, buf)) = active.take() {
                    out.push(PrefPropChunk {
                        raw_name,
                        parsed_index: parsed_idx,
                        doc_order,
                        span: ByteSpan { start, end: ev_end },
                        value: buf,
                    });
                    doc_order += 1;
                }
            }
            _ => {}
        }
    }

    Ok((out, max_other_pid))
}

fn sync_has_bibliography_attr(pref_xml: &str, has_bib: bool) -> (String, bool) {
    let desired = if has_bib { "1" } else { "0" };
    let opposite = if has_bib { "0" } else { "1" };
    let desired_attr = format!(r#"hasBibliography="{desired}""#);
    let opposite_attr = format!(r#"hasBibliography="{opposite}""#);

    if pref_xml.contains(&desired_attr) {
        return (pref_xml.to_string(), false);
    }
    if pref_xml.contains(&opposite_attr) {
        return (pref_xml.replacen(&opposite_attr, &desired_attr, 1), true);
    }
    if has_bib {
        if let Some(pos) = pref_xml.find("<style ") {
            let rest = &pref_xml[pos..];
            if let Some(rel_end) = rest.find("/>").or_else(|| rest.find('>')) {
                let ins = pos + rel_end;
                let mut out = String::with_capacity(pref_xml.len() + 24);
                out.push_str(&pref_xml[..ins]);
                out.push_str(r#" hasBibliography="1""#);
                out.push_str(&pref_xml[ins..]);
                return (out, true);
            }
        }
    }
    (pref_xml.to_string(), false)
}

fn repair_zotero_prefs(
    custom_xml: Option<&str>,
    has_zotero_fields: bool,
    has_bib_field: bool,
    warnings: &mut Vec<String>,
) -> Result<(Option<String>, bool, Option<RepairedZoteroPrefs>), CiteError> {
    if let Some(xml) = custom_xml {
        let (mut entries, max_other_pid) = collect_all_zotero_pref_props(xml)?;
        if !entries.is_empty() {
            let old_chunk_count = entries.len();
            let chunking_broken = entries.iter().enumerate().any(|(idx, e)| {
                let expected_name = format!("ZOTERO_PREF_{}", idx + 1);
                let is_last = idx + 1 == old_chunk_count;
                let char_len = e.value.chars().count();
                e.raw_name != expected_name
                    || e.parsed_index != Some(idx + 1)
                    || e.doc_order != idx
                    || char_len > 255
                    || (!is_last && char_len != 255)
                    || (is_last && old_chunk_count > 1 && e.value.is_empty())
            });

            entries.sort_by_key(|e| (e.parsed_index.unwrap_or(0), e.doc_order));
            let assembled: String = entries.iter().map(|e| e.value.as_str()).collect();
            let parsed = match parse_zotero_pref_xml(&assembled, old_chunk_count) {
                Ok(p) => p,
                Err(err) => {
                    warnings.push(format!(
                        "docProps/custom.xml ZOTERO_PREF_* XML is unparseable ({err}); skipped pref repair"
                    ));
                    return Ok((None, false, None));
                }
            };

            let old_has_bib = parsed.has_bibliography;
            let (synced_pref, bib_changed) = if has_bib_field && old_has_bib != Some(true) {
                sync_has_bibliography_attr(&assembled, true)
            } else if !has_bib_field && old_has_bib == Some(true) {
                sync_has_bibliography_attr(&assembled, false)
            } else {
                (assembled.clone(), false)
            };

            if !chunking_broken && !bib_changed {
                return Ok((None, false, None));
            }

            verify_well_formed_xml(&synced_pref)?;
            let chunks = chunk_zotero_pref(&synced_pref);
            let new_chunk_count = chunks.len();
            let new_props = render_property_elements(&chunks, max_other_pid + 1);
            let close_idx =
                xml.rfind("</Properties>")
                    .ok_or_else(|| wordx_span::SpanError::XmlParse {
                        offset: xml.len(),
                        detail: "missing </Properties> in docProps/custom.xml".into(),
                    })?;

            let mut patches = PatchSet::new();
            for e in &entries {
                patches.delete(e.span);
            }
            patches.insert_at(close_idx, new_props);
            let updated_xml = patches.apply(xml)?;
            verify_well_formed_xml(&updated_xml)?;

            return Ok((
                Some(updated_xml),
                false,
                Some(RepairedZoteroPrefs {
                    custom_xml_created: false,
                    rechunked: chunking_broken,
                    old_chunk_count,
                    new_chunk_count,
                    has_bibliography_updated: if bib_changed {
                        Some((old_has_bib.unwrap_or(false), has_bib_field))
                    } else {
                        None
                    },
                }),
            ));
        }
    }

    if !has_zotero_fields {
        return Ok((None, false, None));
    }

    let created_new_file = custom_xml.is_none();
    let sess = generate_citation_id();
    let (base_custom, _) = ensure_zotero_prefs(custom_xml, None, &sess)?;
    let (final_custom, has_bib_updated) = if has_bib_field {
        let (marked, _) = mark_zotero_has_bibliography(Some(&base_custom), None, &sess)?;
        (marked, Some((false, true)))
    } else {
        (base_custom, None)
    };
    let (new_entries, _) = collect_all_zotero_pref_props(&final_custom)?;
    Ok((
        Some(final_custom),
        created_new_file,
        Some(RepairedZoteroPrefs {
            custom_xml_created: created_new_file,
            rechunked: true,
            old_chunk_count: 0,
            new_chunk_count: new_entries.len(),
            has_bibliography_updated: has_bib_updated,
        }),
    ))
}

fn repair_endnote_field_if_needed(
    part_name: &str,
    xml: &str,
    index: &DocumentIndex,
    field: &wordx_span::FieldSpan,
    patches: &mut PatchSet,
    repaired: &mut Vec<RepairedEndNoteField>,
    warnings: &mut Vec<String>,
) {
    if field.balanced && field.separate_run_span.is_some() && !field.display_text.trim().is_empty()
    {
        return;
    }

    let parsed = match parse_endnote_en_cite_field(&field.instr_text, field.fld_data.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            warnings.push(format!(
                "{part_name}: EndNote field {} metadata unreadable ({err}); skipped repair",
                field.index
            ));
            return;
        }
    };
    let Some(display_text) = synthesize_endnote_display_text(&parsed) else {
        warnings.push(format!(
            "{part_name}: EndNote field {} has no <DisplayText> or Author/Year metadata; skipped repair",
            field.index
        ));
        return;
    };

    let para_end = field
        .para_idx
        .and_then(|pi| index.paragraphs.get(pi))
        .map_or(xml.len(), |p| p.span.end);

    if !field.balanced && field.separate_run_span.is_none() {
        let instr_end = find_unbalanced_endnote_instr_end(xml, field.begin_run_span.end, para_end);
        if contains_revision_tag(&xml[field.begin_run_span.start..instr_end]) {
            warnings.push(format!(
                "{part_name}: EndNote field {} overlaps Track Changes; skipped structural repair",
                field.index
            ));
            return;
        }
        let run_style = extract_field_run_style(field.begin_run_span.slice(xml));
        let fld_rpr = RunBuilder::from_style("", &run_style).build_rpr_xml();
        let disp_run = RunBuilder::from_style(&display_text, &run_style).build_xml();
        patches.replace(
            ByteSpan {
                start: instr_end,
                end: instr_end,
            },
            format!(
                "<w:r>{fld_rpr}<w:fldChar w:fldCharType=\"separate\"/></w:r>{disp_run}<w:r>{fld_rpr}<w:fldChar w:fldCharType=\"end\"/></w:r>"
            ),
        );
        repaired.push(RepairedEndNoteField {
            part: part_name.to_string(),
            field_index: field.index,
            para_idx: field.para_idx,
            kind: "missing_separate_and_end".to_string(),
            display_text,
        });
    } else if !field.balanced {
        let Some(sep_span) = field.separate_run_span else {
            return;
        };
        if contains_revision_tag(&xml[field.begin_run_span.start..sep_span.end]) {
            warnings.push(format!(
                "{part_name}: EndNote field {} overlaps Track Changes; skipped structural repair",
                field.index
            ));
            return;
        }
        let run_style = extract_field_run_style(field.begin_run_span.slice(xml));
        let fld_rpr = RunBuilder::from_style("", &run_style).build_rpr_xml();
        let (insert_pos, payload_xml, effective_disp) = if field.display_text.trim().is_empty() {
            let disp_run = RunBuilder::from_style(&display_text, &run_style).build_xml();
            (
                sep_span.end,
                format!("{disp_run}<w:r>{fld_rpr}<w:fldChar w:fldCharType=\"end\"/></w:r>"),
                display_text,
            )
        } else {
            let disp_end = find_unbalanced_endnote_display_end(xml, sep_span.end, para_end);
            (
                disp_end,
                format!("<w:r>{fld_rpr}<w:fldChar w:fldCharType=\"end\"/></w:r>"),
                field.display_text.clone(),
            )
        };
        patches.replace(
            ByteSpan {
                start: insert_pos,
                end: insert_pos,
            },
            payload_xml,
        );
        repaired.push(RepairedEndNoteField {
            part: part_name.to_string(),
            field_index: field.index,
            para_idx: field.para_idx,
            kind: "missing_end".to_string(),
            display_text: effective_disp,
        });
    } else if field.separate_run_span.is_none() {
        let Some(end_span) = field.end_run_span else {
            return;
        };
        if contains_revision_tag(field.full_span.slice(xml)) {
            warnings.push(format!(
                "{part_name}: EndNote field {} overlaps Track Changes; skipped structural repair",
                field.index
            ));
            return;
        }
        let run_style = extract_field_run_style(field.begin_run_span.slice(xml));
        let fld_rpr = RunBuilder::from_style("", &run_style).build_rpr_xml();
        let disp_run = RunBuilder::from_style(&display_text, &run_style).build_xml();
        patches.replace(
            ByteSpan {
                start: end_span.start,
                end: end_span.start,
            },
            format!("<w:r>{fld_rpr}<w:fldChar w:fldCharType=\"separate\"/></w:r>{disp_run}"),
        );
        repaired.push(RepairedEndNoteField {
            part: part_name.to_string(),
            field_index: field.index,
            para_idx: field.para_idx,
            kind: "missing_separate".to_string(),
            display_text,
        });
    } else if let (Some(sep_span), Some(end_span)) = (field.separate_run_span, field.end_run_span) {
        let disp_span = ByteSpan {
            start: sep_span.end,
            end: end_span.start,
        };
        if contains_revision_tag(disp_span.slice(xml)) {
            warnings.push(format!(
                "{part_name}: EndNote field {} display runs overlap Track Changes; skipped display repair",
                field.index
            ));
            return;
        }
        let run_style = extract_field_run_style(field.full_span.slice(xml));
        let disp_run = RunBuilder::from_style(&display_text, &run_style).build_xml();
        patches.replace(disp_span, disp_run);
        repaired.push(RepairedEndNoteField {
            part: part_name.to_string(),
            field_index: field.index,
            para_idx: field.para_idx,
            kind: "empty_display".to_string(),
            display_text,
        });
    }
}

fn synthesize_endnote_display_text(parsed: &EndNoteFieldData) -> Option<String> {
    if parsed.cites.is_empty() {
        return None;
    }
    if parsed.cites.len() == 1 {
        if let Some(dt) = parsed.cites[0]
            .display_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(dt.to_string());
        }
    } else if let Some(dt0) = parsed.cites[0]
        .display_text
        .as_deref()
        .map(str::trim)
        .filter(|s| s.starts_with('(') && s.ends_with(')'))
    {
        return Some(dt0.to_string());
    }

    let mut segs = Vec::new();
    for cite in &parsed.cites {
        if let Some(dt) = cite
            .display_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let inner = dt
                .strip_prefix('(')
                .and_then(|s| s.strip_suffix(')'))
                .unwrap_or(dt)
                .trim();
            if !inner.is_empty() {
                segs.push(inner.to_string());
                continue;
            }
        }
        let author = cite
            .author
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                cite.record
                    .as_ref()
                    .and_then(|r| r.authors.first())
                    .map(|a| a.split(',').next().unwrap_or(a).trim())
                    .filter(|s| !s.is_empty())
            });
        let year = cite
            .year
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                cite.record
                    .as_ref()
                    .and_then(|r| r.year.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        match (author, year) {
            (Some(a), Some(y)) => segs.push(format!("{a}, {y}")),
            (Some(a), None) => segs.push(a.to_string()),
            (None, Some(y)) => segs.push(y.to_string()),
            (None, None) => {}
        }
    }
    if segs.is_empty() {
        None
    } else {
        Some(format!("({})", segs.join("; ")))
    }
}

fn find_unbalanced_endnote_instr_end(xml: &str, from: usize, para_end: usize) -> usize {
    let slice = &xml[from..para_end.min(xml.len())];
    let mut reader = Reader::from_str(slice);
    reader.config_mut().trim_text(false);
    let mut last_end = from;
    let mut run_depth = 0usize;
    let mut run_has_instr = false;
    let mut run_has_fldchar = false;

    loop {
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(e) => e,
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Start(ref e) => match e.name().as_ref() {
                "w:r" if run_depth == 0 => {
                    run_depth = 1;
                    run_has_instr = false;
                    run_has_fldchar = false;
                }
                "w:r" => run_depth += 1,
                "w:instrText" if run_depth == 1 => run_has_instr = true,
                "w:fldChar" if run_depth == 1 => run_has_fldchar = true,
                "w:ins" | "w:del" | "w:p" | "w:fldSimple" | "w:sdt" | "m:oMath"
                    if run_depth == 0 =>
                {
                    break;
                }
                _ => {}
            },
            Event::Empty(ref e) => match e.name().as_ref() {
                "w:instrText" if run_depth == 1 => run_has_instr = true,
                "w:fldChar" if run_depth == 1 => run_has_fldchar = true,
                _ => {}
            },
            Event::End(ref e) if e.name().as_ref() == "w:r" => {
                if run_depth == 1 {
                    run_depth = 0;
                    if run_has_instr && !run_has_fldchar {
                        last_end = from + ev_end;
                    } else {
                        break;
                    }
                } else {
                    run_depth = run_depth.saturating_sub(1);
                }
            }
            _ => {}
        }
    }
    last_end
}

fn find_unbalanced_endnote_display_end(xml: &str, from: usize, para_end: usize) -> usize {
    let slice = &xml[from..para_end.min(xml.len())];
    let mut reader = Reader::from_str(slice);
    reader.config_mut().trim_text(false);
    let mut last_end = from;
    let mut run_depth = 0usize;
    let mut run_has_fldchar = false;
    let mut run_has_wt = false;

    loop {
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(e) => e,
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Start(ref e) => match e.name().as_ref() {
                "w:r" if run_depth == 0 => {
                    run_depth = 1;
                    run_has_fldchar = false;
                    run_has_wt = false;
                }
                "w:r" => run_depth += 1,
                "w:fldChar" if run_depth == 1 => run_has_fldchar = true,
                "w:t" if run_depth == 1 => run_has_wt = true,
                "w:ins" | "w:del" | "w:p" | "w:fldSimple" | "w:sdt" | "m:oMath"
                    if run_depth == 0 =>
                {
                    break;
                }
                _ => {}
            },
            Event::Empty(ref e) => match e.name().as_ref() {
                "w:fldChar" if run_depth == 1 => run_has_fldchar = true,
                "w:t" if run_depth == 1 => run_has_wt = true,
                _ => {}
            },
            Event::End(ref e) if e.name().as_ref() == "w:r" => {
                if run_depth == 1 {
                    run_depth = 0;
                    if run_has_wt && !run_has_fldchar {
                        last_end = from + ev_end;
                    } else {
                        break;
                    }
                } else {
                    run_depth = run_depth.saturating_sub(1);
                }
            }
            _ => {}
        }
    }
    last_end
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::audit_citations_in_parts;
    use crate::backend::{BibEntry, ZoteroLiveBuilder, build_zotero_bib_field_xml};
    use crate::custom_props::{default_zotero_pref_xml, read_zotero_prefs};
    use crate::validate::validate_citations;
    use wordx_span::RunStyle;

    fn sample_entry(key: &str, author: &str, year: &str) -> BibEntry {
        BibEntry {
            key: key.to_string(),
            uri: format!("http://zotero.org/users/100/items/{key}"),
            title: format!("Title for {key}"),
            first_author: author.to_string(),
            year: year.to_string(),
            csl_json: json!({
                "id": key,
                "type": "article-journal",
                "title": format!("Title for {key}"),
                "author": [{ "family": author }],
                "issued": { "date-parts": [[year.parse::<i64>().unwrap_or(2020)]] }
            }),
        }
    }

    fn wrap_doc(body: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}</w:body></w:document>"#
        )
    }

    #[test]
    fn repairs_broken_rtf_escapes_without_touching_valid_citations() {
        let e1 = sample_entry("K1", "Smith", "2020");
        let e2 = sample_entry("K2", "Frierson", "2013");

        let valid_field = ZoteroLiveBuilder::build_field_xml("valid001", &[e1], "1", true).unwrap();
        let broken_field = ZoteroLiveBuilder::build_field_xml("brok0002", &[e2], "2", true)
            .unwrap()
            .replace(r"\\super", r"\super")
            .replace(r"\\nosupersub", r"\nosupersub");

        let doc = wrap_doc(&format!(
            "<w:p>{valid_field}<w:r><w:t xml:space=\"preserve\"> and </w:t></w:r>{broken_field}</w:p>"
        ));
        let (custom, _) = ensure_zotero_prefs(None, None, "sess1").unwrap();

        let idx_before = DocumentIndex::parse(&doc).unwrap();
        assert!(!validate_citations(&doc, &idx_before).is_ok());

        let res = repair_citations_in_parts(&[("word/document.xml", &doc)], Some(&custom)).unwrap();
        assert_eq!(res.report.rtf_escapes_repaired.len(), 1);
        assert_eq!(res.report.rtf_escapes_repaired[0].fixed_sequences, 2);
        assert!(res.report.citation_ids_reassigned.is_empty());
        assert!(res.report.display_runs_normalized.is_empty());

        let repaired_doc = &res.updated_parts[0].1;
        // Already valid field must stay 100% verbatim untouched (never re-serialized)
        assert!(repaired_doc.contains(&valid_field));

        let idx_after = DocumentIndex::parse(repaired_doc).unwrap();
        assert!(validate_citations(repaired_doc, &idx_after).is_ok());
    }

    #[test]
    fn repairs_duplicate_ids_across_parts_empty_display_and_broken_pref_chunks() {
        let e1 = sample_entry("K1", "Smith", "2020");
        let e2 = sample_entry("K2", "Smith", "2021");

        // Duplicate citationID across document.xml and footnotes.xml, plus empty display run
        let f_doc = ZoteroLiveBuilder::build_field_xml("dupID111", &[e1], "1", false).unwrap();
        let f_fn_empty_disp =
            ZoteroLiveBuilder::build_field_xml("dupID111", &[e2], "(Smith, 2021)", false)
                .unwrap()
                .replace("<w:t>(Smith, 2021)</w:t>", "<w:t></w:t>");
        let bib = build_zotero_bib_field_xml(&RunStyle::default());

        let doc = wrap_doc(&format!("<w:p>{f_doc}</w:p><w:p>{bib}</w:p>"));
        let footnotes = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:id="1"><w:p>{f_fn_empty_disp}</w:p></w:footnote></w:footnotes>"#
        );

        // Oversized (>255 char) and unindexed ZOTERO_PREF chunk with hasBibliography="0"
        let long_pref = default_zotero_pref_xml(
            Some(
                "http://www.zotero.org/styles/nature-with-very-long-identifier-padding-to-exceed-two-hundred-fifty-five-characters-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
            ),
            "sess-long",
        );
        assert!(long_pref.chars().count() > 255);
        let broken_custom = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">
  <property fmtid="{{D5CDD505-2E9C-101B-9397-08002B2CF9AE}}" pid="2" name="ZOTERO_PREF"><vt:lpwstr>{}</vt:lpwstr></property>
</Properties>"#,
            escape_xml_text(&long_pref)
        );

        let res = repair_citations_in_parts(
            &[
                ("word/document.xml", &doc),
                ("word/footnotes.xml", &footnotes),
            ],
            Some(&broken_custom),
        )
        .unwrap();

        assert_eq!(res.report.citation_ids_reassigned.len(), 1);
        assert_eq!(res.report.citation_ids_reassigned[0].old_id, "dupID111");
        assert_ne!(res.report.citation_ids_reassigned[0].new_id, "dupID111");
        assert_eq!(res.report.display_runs_normalized.len(), 1);
        assert_eq!(res.report.display_runs_normalized[0].after, "(Smith, 2021)");

        let pref_rep = res.report.prefs_repaired.as_ref().unwrap();
        assert!(pref_rep.rechunked);
        assert_eq!(pref_rep.old_chunk_count, 1);
        assert!(pref_rep.new_chunk_count >= 2);
        assert_eq!(pref_rep.has_bibliography_updated, Some((false, true)));

        let new_custom = res.updated_custom_xml.as_deref().unwrap();
        let parsed_prefs = read_zotero_prefs(Some(new_custom)).unwrap().unwrap();
        assert_eq!(parsed_prefs.has_bibliography, Some(true));
        assert_eq!(parsed_prefs.chunk_count, pref_rep.new_chunk_count);

        // Verify post-repair audit is 100% clean
        let repaired_fn = &res
            .updated_parts
            .iter()
            .find(|(p, _)| p == "word/footnotes.xml")
            .unwrap()
            .1;
        let audit = audit_citations_in_parts(
            &[
                ("word/document.xml", &doc),
                ("word/footnotes.xml", repaired_fn),
            ],
            Some(new_custom),
            None,
            None,
        )
        .unwrap();
        assert!(
            audit.is_clean,
            "expected clean audit after repair: {audit:?}"
        );
    }

    #[test]
    fn repairs_unbalanced_endnote_fields_and_base64_fld_data() {
        let b64_payload = "PEVuZE5vdGU+PENpdGU+PEF1dGhvcj5UYXlsb3I8L0F1dGhvcj48WWVhcj4yMDIyPC9ZZWFyPjxSZWNOdW0+ODg8L1JlY051bT48L0NpdGU+PC9FbmROb3RlPg==";
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>Inline unbalanced: </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Smith&lt;/Author&gt;&lt;Year&gt;2020&lt;/Year&gt;&lt;RecNum&gt;41&lt;/RecNum&gt;&lt;DisplayText&gt;(Smith, 2020)&lt;/DisplayText&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r><w:r><w:t> trailing text.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Missing separate with fldData: </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"><w:fldData>{b64}</w:fldData></w:fldChar></w:r><w:r><w:instrText xml:space="preserve"> ADDIN EN.CITE </w:instrText></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                r#"</w:body></w:document>"#
            ),
            b64 = b64_payload
        );

        let res = repair_citations_in_parts(&[("word/document.xml", &doc)], None).unwrap();
        assert_eq!(res.report.endnote_fields_repaired.len(), 2);
        assert_eq!(
            res.report.endnote_fields_repaired[0].kind,
            "missing_separate_and_end"
        );
        assert_eq!(
            res.report.endnote_fields_repaired[0].display_text,
            "(Smith, 2020)"
        );
        assert_eq!(
            res.report.endnote_fields_repaired[1].kind,
            "missing_separate"
        );
        assert_eq!(
            res.report.endnote_fields_repaired[1].display_text,
            "(Taylor, 2022)"
        );
        assert!(res.updated_custom_xml.is_none());

        let repaired_doc = &res.updated_parts[0].1;
        assert!(repaired_doc.contains(" trailing text."));
        let idx_after = DocumentIndex::parse(repaired_doc).unwrap();
        assert_eq!(idx_after.fields.len(), 2);
        assert!(idx_after.fields.iter().all(|f| f.balanced));
        assert_eq!(idx_after.fields[0].display_text, "(Smith, 2020)");
        assert_eq!(idx_after.fields[1].display_text, "(Taylor, 2022)");
        assert!(crate::validate::validate_citations(repaired_doc, &idx_after).is_ok());
    }
}
