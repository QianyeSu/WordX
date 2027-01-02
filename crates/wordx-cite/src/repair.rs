use std::collections::HashSet;

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wordx_span::{ByteSpan, DocumentIndex, PatchSet, RunBuilder, verify_well_formed_xml};

use crate::CiteError;
use crate::audit::detect_zotero_modified_lock;
use crate::backend::generate_citation_id;
use crate::bib_sync::{
    FieldRunKind, build_chunked_instr_runs, build_field_xml_from_payload, csl_html_to_ooxml_runs,
    extract_field_run_style, format_author_year_items, is_simple_field, patch_field_run_region,
    preserve_markers_around_field, strip_csl_inline_html, update_payload_properties,
};
use crate::custom_props::{
    chunk_zotero_pref, ensure_zotero_prefs, mark_zotero_has_bibliography, parse_zotero_pref_xml,
    render_property_elements,
};
use crate::detect::{CitationKind, classify_instr, extract_zotero_json_slice};
use crate::endnote::{
    parse_endnote_en_cite_field, synthesize_endnote_display_text, validate_endnote_xml_payload,
};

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

/// Options controlling `repair_citations_in_parts_with_options`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairOptions {
    /// Safely lift intact `ADDIN ZOTERO_ITEM` / `ADDIN ZOTERO_BIBL` fields out of
    /// `<w:ins ...>...</w:ins>` Track Changes markup via `PatchSet`.
    #[serde(default)]
    pub unwrap_track_hazards: bool,
}

/// Record of an intact Zotero field safely lifted out of `<w:ins>` Track Changes markup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnwrappedTrackHazard {
    pub part: String,
    pub field_index: usize,
    pub kind: CitationKind,
    pub para_idx: Option<usize>,
    pub citation_id: Option<String>,
    pub snippet: String,
}

/// Record of a Zotero field overlapping `<w:del>` (or unbalanced/unparseable) Track Changes
/// that cannot be safely unwrapped without silently deleting or corrupting user text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnrecoverableTrackHazard {
    pub part: String,
    pub field_index: usize,
    pub kind: CitationKind,
    pub para_idx: Option<usize>,
    pub citation_id: Option<String>,
    pub reason: String,
    pub snippet: String,
}

/// Record of a manually-modified or desynced Zotero citation lock state detected during repair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModifiedLockCitation {
    pub part: String,
    pub field_index: usize,
    pub para_idx: Option<usize>,
    pub citation_id: Option<String>,
    pub reason: String,
    pub display_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_text: Option<String>,
}

/// Summary of track-changes hazard unwrapping on an XML part.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UnwrapTrackHazardsReport {
    pub modified: bool,
    pub parts_modified: Vec<String>,
    pub unwrapped: Vec<UnwrappedTrackHazard>,
    pub unrecoverable: Vec<UnrecoverableTrackHazard>,
    pub warnings: Vec<String>,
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

/// Complete report returned by `repair_citations_in_parts_with_options`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CiteRepairReport {
    pub parts_scanned: Vec<String>,
    pub parts_modified: Vec<String>,
    pub rtf_escapes_repaired: Vec<RepairedRtfEscape>,
    pub citation_ids_reassigned: Vec<ReassignedCitationId>,
    pub display_runs_normalized: Vec<NormalizedDisplayRun>,
    #[serde(default)]
    pub endnote_fields_repaired: Vec<RepairedEndNoteField>,
    #[serde(default)]
    pub unwrapped_track_hazards: Vec<UnwrappedTrackHazard>,
    #[serde(default)]
    pub unrecoverable_track_hazards: Vec<UnrecoverableTrackHazard>,
    #[serde(default)]
    pub modified_lock_citations: Vec<ModifiedLockCitation>,
    #[serde(default)]
    pub modified_lock_count: usize,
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
    in_revision: bool,
}

/// Surgically repairs corrupted Zotero RTF JSON escapes, colliding `citationID`s,
/// empty/desynced display runs, and malformed/unindexed/oversized `ZOTERO_PREF_*`
/// chunks + `hasBibliography` without re-serializing already valid citations, with
/// explicit `RepairOptions` (such as `unwrap_track_hazards` to lift intact Zotero
/// fields out of `<w:ins>`).
pub fn repair_citations_in_parts_with_options(
    parts: &[(&str, &str)],
    custom_xml: Option<&str>,
    options: RepairOptions,
) -> Result<CiteRepairResult, CiteError> {
    let mut report = CiteRepairReport::default();
    let mut working_xmls: Vec<String> = parts.iter().map(|&(_, xml)| xml.to_string()).collect();
    let mut modified_flags = vec![false; parts.len()];

    if options.unwrap_track_hazards {
        for (part_idx, &(part_name, xml)) in parts.iter().enumerate() {
            let (updated_opt, unwrap_rep) = unwrap_zotero_track_hazards_in_part(part_name, xml)?;
            report.unwrapped_track_hazards.extend(unwrap_rep.unwrapped);
            report
                .unrecoverable_track_hazards
                .extend(unwrap_rep.unrecoverable);
            report.warnings.extend(unwrap_rep.warnings);
            if let Some(updated) = updated_opt {
                working_xmls[part_idx] = updated;
                modified_flags[part_idx] = true;
            }
        }
    }

    let mut part_outputs: Vec<String> = working_xmls.clone();
    let mut part_patches: Vec<PatchSet> = (0..parts.len()).map(|_| PatchSet::new()).collect();

    let mut has_zotero_fields = false;
    let mut has_bib_field = false;
    let mut zotero_fields: Vec<ParsedZoteroField> = Vec::new();
    let mut used_ids: HashSet<String> = HashSet::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    for (part_idx, &(part_name, _)) in parts.iter().enumerate() {
        let xml = working_xmls[part_idx].as_str();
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

            if let Some((lock_reason, cached_text)) =
                detect_zotero_modified_lock(field, part_name, &payload)
            {
                report.modified_lock_count += 1;
                report.modified_lock_citations.push(ModifiedLockCitation {
                    part: part_name.to_string(),
                    field_index: field.index,
                    para_idx: field.para_idx,
                    citation_id: citation_id.clone(),
                    reason: lock_reason,
                    display_text: field.display_text.clone(),
                    cached_text,
                });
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
                in_revision: field.in_revision,
            });
        }
    }

    for mut pf in zotero_fields {
        let part_name = parts[pf.part_idx].0;
        let xml = working_xmls[pf.part_idx].as_str();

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

        let is_simple = is_simple_field(field_slice, pf.begin_run_span, pf.separate_run_span);
        if (pf.separate_run_span.is_none() || pf.end_run_span.is_none() || is_simple)
            && (pf.in_revision || contains_any_revision_tag(field_slice))
        {
            report.warnings.push(format!(
                "{}: field {} overlaps Track Changes; skipped structural field rebuild",
                part_name, pf.field_index
            ));
            continue;
        }

        let mut instr_patched = false;
        let mut disp_patched = false;

        if let (Some(sep_span), Some(end_span)) = (pf.separate_run_span, pf.end_run_span)
            && !is_simple
        {
            if pf.begin_run_span.end > sep_span.start || sep_span.end > end_span.start {
                report.warnings.push(format!(
                    "{}: field {} has overlapping field spans; skipped",
                    part_name, pf.field_index
                ));
                continue;
            }

            let disp_span = ByteSpan {
                start: sep_span.end,
                end: end_span.start,
            };
            let disp_slice = disp_span.slice(xml);
            let disp_blocked = target_display_opt.is_some()
                && (pf.in_revision || contains_any_revision_tag(disp_slice));
            let do_backfill = props_need_backfill && !disp_blocked;
            if do_backfill && let Some(ref target_disp) = target_display_opt {
                update_payload_properties(&mut pf.payload, target_disp, superscript);
            }

            if rtf_changed || need_id_reassign || do_backfill {
                let instr_span = ByteSpan {
                    start: pf.begin_run_span.end,
                    end: sep_span.start,
                };
                let instr_slice = instr_span.slice(xml);
                if pf.in_revision || contains_any_revision_tag(instr_slice) {
                    report.warnings.push(format!(
                        "{}: field {} instruction runs overlap Track Changes; skipped instruction rewrite",
                        part_name, pf.field_index
                    ));
                } else {
                    let json_out = if need_id_reassign || do_backfill {
                        serde_json::to_string(&pf.payload)?
                    } else {
                        pf.sanitized_json.clone()
                    };
                    let full_instr = format!(" ADDIN ZOTERO_ITEM CSL_CITATION {json_out} ");
                    let instr_xml = build_chunked_instr_runs(&full_instr, &run_style);
                    patch_field_run_region(
                        xml,
                        instr_span,
                        FieldRunKind::Instr,
                        &instr_xml,
                        &mut part_patches[pf.part_idx],
                    )?;
                    instr_patched = true;
                }
            }

            if let Some(ref target_disp) = target_display_opt {
                if disp_blocked {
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
                    let disp_run = csl_html_to_ooxml_runs(target_disp, &disp_style, superscript);
                    patch_field_run_region(
                        xml,
                        disp_span,
                        FieldRunKind::Display,
                        &disp_run,
                        &mut part_patches[pf.part_idx],
                    )?;
                    disp_patched = true;
                }
            }
        } else {
            if props_need_backfill && let Some(ref target_disp) = target_display_opt {
                update_payload_properties(&mut pf.payload, target_disp, superscript);
            }
            let final_disp = target_display_opt
                .clone()
                .unwrap_or_else(|| pf.display_text.clone());
            let rebuilt =
                build_field_xml_from_payload(&pf.payload, &final_disp, superscript, &run_style)?;
            let replacement = preserve_markers_around_field(field_slice, rebuilt);
            part_patches[pf.part_idx].replace(pf.full_span, replacement);
            instr_patched = rtf_changed || need_id_reassign || props_need_backfill;
            disp_patched = target_display_opt.is_some();
        }

        if !instr_patched && !disp_patched {
            continue;
        }

        let effective_cid = if instr_patched {
            new_id.clone().or_else(|| pf.citation_id.clone())
        } else {
            pf.citation_id.clone()
        };
        if instr_patched && rtf_changed {
            report.rtf_escapes_repaired.push(RepairedRtfEscape {
                part: part_name.to_string(),
                field_index: pf.field_index,
                para_idx: pf.para_idx,
                citation_id: effective_cid.clone(),
                fixed_sequences: pf.rtf_fixed_count,
            });
        }
        if instr_patched && let Some(reassigned) = new_id {
            report.citation_ids_reassigned.push(ReassignedCitationId {
                part: part_name.to_string(),
                field_index: pf.field_index,
                para_idx: pf.para_idx,
                old_id,
                new_id: reassigned,
            });
        }
        if disp_patched && let Some(target_disp) = target_display_opt {
            report.display_runs_normalized.push(NormalizedDisplayRun {
                part: part_name.to_string(),
                field_index: pf.field_index,
                para_idx: pf.para_idx,
                citation_id: effective_cid,
                before: pf.display_text,
                after: strip_csl_inline_html(&target_disp),
                source: display_source,
            });
        }
    }

    for (idx, patches) in part_patches.into_iter().enumerate() {
        if !patches.is_empty() {
            let updated = patches.apply(&working_xmls[idx])?;
            verify_well_formed_xml(&updated)?;
            part_outputs[idx] = updated;
            modified_flags[idx] = true;
        }
        if modified_flags[idx] {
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
        .filter(|(idx, _)| modified_flags[*idx])
        .map(|(idx, &(name, _))| (name.to_string(), part_outputs[idx].clone()))
        .collect();

    report.repairs_applied = report.rtf_escapes_repaired.len()
        + report.citation_ids_reassigned.len()
        + report.display_runs_normalized.len()
        + report.endnote_fields_repaired.len()
        + report.unwrapped_track_hazards.len()
        + usize::from(report.prefs_repaired.is_some());

    Ok(CiteRepairResult {
        updated_parts,
        updated_custom_xml,
        custom_xml_created,
        report,
    })
}

/// Returns `true` when `rest_from_next` starts with an RTF control word from `words`
/// bounded by a non-alphabetic character (e.g. space, digit, `{`, `}`, `\`, `"`).
fn starts_with_rtf_word(rest_from_next: &str, words: &[&str]) -> bool {
    words.iter().any(|word| {
        rest_from_next
            .strip_prefix(word)
            .is_some_and(|tail| !tail.starts_with(|c: char| c.is_ascii_alphabetic()))
    })
}

/// Returns `true` when `rest_from_next` looks like a decimal RTF `\uN` command
/// (non-zero-padded 4+ decimal digits followed by an RTF replacement marker like `?` or `\'`).
fn is_rtf_decimal_u_command(rest_from_next: &str) -> bool {
    let Some(after_u) = rest_from_next.strip_prefix('u') else {
        return false;
    };
    let digit_count = after_u.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_count < 4 || after_u.starts_with('0') {
        return false;
    }
    let after_digits = &after_u[digit_count..];
    after_digits.starts_with('?')
        || after_digits.starts_with(r"\'")
        || after_digits.starts_with(" ?")
}

/// Sanitizes unescaped RTF control backslashes (such as `\super`, `\nosupersub`,
/// `\i`, `\scaps`, `\ul`, `\b`, `\f0`, `\rquote`, `\tab`, decimal `\u8217?`) inside
/// JSON string literals without double-escaping already valid `\\super` sequences.
pub fn sanitize_zotero_json_rtf_escapes(raw: &str) -> (String, usize) {
    const RTF_N_WORDS: &[&str] = &[
        "nosupersub",
        "nowidctlpar",
        "nowrap",
        "noline",
        "noproof",
        "nonshppict",
        "nocwrap",
        "noextrasprl",
        "nofchars",
        "nofcharsws",
        "nofpages",
        "nofwords",
        "nogrowautofit",
        "noindlist",
        "nolnhtadjtbl",
        "nonesttables",
        "nosnap",
        "nospaceforul",
        "notabind",
        "nouicompat",
        "noultrlspc",
        "noxlattoyen",
    ];
    const RTF_R_WORDS: &[&str] = &[
        "rquote",
        "rdblquote",
        "ri",
        "row",
        "rtlch",
        "rtlpar",
        "rtlrow",
        "rtldoc",
        "rtlsect",
        "rtlgutter",
        "rtlmark",
        "revauth",
        "revdttm",
        "revised",
        "revprop",
        "revtbl",
        "rbrace",
        "red",
        "reset",
        "renum",
        "rin",
        "rmargin",
    ];
    const RTF_T_WORDS: &[&str] = &[
        "tab",
        "tx",
        "tqdec",
        "tqr",
        "tqc",
        "tldot",
        "tlhyph",
        "tlmdot",
        "tlth",
        "tlul",
        "trowd",
        "trleft",
        "trgaph",
        "trrh",
        "trhdr",
        "trkeep",
        "trqc",
        "trql",
        "trqr",
        "trpadd",
        "trsp",
        "trwWidth",
        "trftsWidth",
        "tc",
        "tcn",
        "tcf",
        "tcl",
        "tcelld",
        "toc",
        "themedata",
    ];

    let mut out = String::with_capacity(raw.len() + 16);
    let mut fixed = 0usize;
    let mut in_string = false;
    let mut i = 0usize;
    let bytes = raw.as_bytes();

    while let Some(ch) = raw[i..].chars().next() {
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
            let Some(next) = raw[i + 1..].chars().next() else {
                break;
            };
            let next_len = next.len_utf8();
            let rest_from_next = &raw[i + 1..];

            let valid_json_escape = match next {
                '\\' | '"' | '/' => true,
                // Reject \b (0x08 BS) and \f (0x0C FF): illegal XML 1.0 control chars
                // and in Zotero JSON they represent single-backslash RTF commands (\b, \b0, \f0).
                'b' | 'f' => false,
                'n' => !starts_with_rtf_word(rest_from_next, RTF_N_WORDS),
                'r' => !starts_with_rtf_word(rest_from_next, RTF_R_WORDS),
                't' => !starts_with_rtf_word(rest_from_next, RTF_T_WORDS),
                'u' => {
                    bytes.len() >= i + 6
                        && bytes[i + 2..i + 6].iter().all(|b| b.is_ascii_hexdigit())
                        && !is_rtf_decimal_u_command(rest_from_next)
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

fn has_rtf_super_command(fmt: &str) -> bool {
    for (idx, _) in fmt.match_indices(r"\super") {
        let after = &fmt[idx + r"\super".len()..];
        if !after.starts_with(|c: char| c.is_ascii_alphabetic()) {
            return true;
        }
    }
    false
}

fn field_slice_has_active_superscript(field_slice: &str) -> bool {
    let wrapped = format!("<w:p>{field_slice}</w:p>");
    let mut reader = Reader::from_str(&wrapped);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = false;
    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut pr_change_depth = 0usize;
    let mut run_depth = 0usize;
    let mut rpr_depth = 0usize;
    let mut run_has_wt = false;
    let mut run_is_sup = false;
    let mut any_wt_run = false;
    let mut any_wt_sup = false;
    let mut any_run_sup = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth += 1,
                _ if fallback_depth > 0 => {}
                "w:txbxContent" => txbx_depth += 1,
                _ if txbx_depth > 0 => {}
                "w:del" | "w:moveFrom" => del_depth += 1,
                _ if del_depth > 0 => {}
                "w:rPrChange" | "w:pPrChange" => pr_change_depth += 1,
                _ if pr_change_depth > 0 => {}
                "w:r" => {
                    if run_depth == 0 {
                        run_depth = 1;
                        rpr_depth = 0;
                        run_has_wt = false;
                        run_is_sup = false;
                    } else {
                        run_depth += 1;
                    }
                }
                "w:rPr" if run_depth == 1 => rpr_depth += 1,
                "w:t" if run_depth == 1 && rpr_depth == 0 => run_has_wt = true,
                "w:vertAlign" if run_depth == 1 && rpr_depth > 0 => {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "w:val" {
                            run_is_sup = attr
                                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                .is_ok_and(|v| v.trim().eq_ignore_ascii_case("superscript"));
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0
                    || txbx_depth > 0
                    || del_depth > 0
                    || pr_change_depth > 0
                    || run_depth != 1
                {
                    continue;
                }
                if rpr_depth > 0 && e.name().as_ref() == "w:vertAlign" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "w:val" {
                            run_is_sup = attr
                                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                .is_ok_and(|v| v.trim().eq_ignore_ascii_case("superscript"));
                        }
                    }
                } else if rpr_depth == 0 && e.name().as_ref() == "w:t" {
                    run_has_wt = true;
                }
            }
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth = fallback_depth.saturating_sub(1),
                _ if fallback_depth > 0 => {}
                "w:txbxContent" => txbx_depth = txbx_depth.saturating_sub(1),
                _ if txbx_depth > 0 => {}
                "w:del" | "w:moveFrom" => del_depth = del_depth.saturating_sub(1),
                _ if del_depth > 0 => {}
                "w:rPrChange" | "w:pPrChange" => {
                    pr_change_depth = pr_change_depth.saturating_sub(1);
                }
                _ if pr_change_depth > 0 => {}
                "w:rPr" if run_depth == 1 => rpr_depth = rpr_depth.saturating_sub(1),
                "w:r" if run_depth > 0 => {
                    if run_depth == 1 {
                        if run_has_wt {
                            any_wt_run = true;
                            if run_is_sup {
                                any_wt_sup = true;
                            }
                        }
                        if run_is_sup {
                            any_run_sup = true;
                        }
                        run_depth = 0;
                        rpr_depth = 0;
                    } else {
                        run_depth -= 1;
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    if any_wt_run { any_wt_sup } else { any_run_sup }
}

fn payload_wants_superscript(payload: &Value, field_slice: &str) -> bool {
    if let Some(fmt) = payload
        .get("properties")
        .and_then(|p| p.get("formattedCitation"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return has_rtf_super_command(fmt) || fmt.contains("<sup>") || fmt.contains("<sup ");
    }
    field_slice_has_active_superscript(field_slice)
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

    if let Some(items) = payload.get("citationItems").and_then(|v| v.as_array())
        && !items.is_empty()
    {
        let derived = format_author_year_items(items);
        return (Some(derived), "citationItems".to_string(), true);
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
                if let Some((_, _, _, _, ref mut buf)) = active
                    && let Ok(t) = wordx_span::decode_general_ref(e)
                {
                    buf.push_str(&t);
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

fn find_style_start_tag_span(pref_xml: &str) -> Option<(usize, usize)> {
    let mut search_from = 0usize;
    while let Some(rel) = pref_xml[search_from..].find("<style") {
        let start = search_from + rel;
        let after = &pref_xml[start + "<style".len()..];
        let valid_boundary = after.starts_with(|c: char| c.is_ascii_whitespace())
            || after.starts_with("/>")
            || after.starts_with('>');
        if !valid_boundary {
            search_from = start + "<style".len();
            continue;
        }
        let bytes = pref_xml.as_bytes();
        let mut i = start + "<style".len();
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            match quote {
                Some(q) if b == q => quote = None,
                Some(_) => {}
                None if b == b'"' || b == b'\'' => quote = Some(b),
                None if b == b'>' => return Some((start, i + 1)),
                None => {}
            }
            i += 1;
        }
        return None;
    }
    None
}

fn find_attr_value_span_in_tag(tag: &str, attr_name: &str) -> Option<(usize, usize)> {
    let bytes = tag.as_bytes();
    let mut i = "<style".len();
    let end_limit = if tag.ends_with("/>") {
        bytes.len() - 2
    } else {
        bytes.len() - 1
    };
    while i < end_limit {
        while i < end_limit && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= end_limit {
            break;
        }
        let name_start = i;
        while i < end_limit && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = &tag[name_start..i];
        while i < end_limit && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < end_limit && bytes[i] == b'=' {
            i += 1;
            while i < end_limit && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < end_limit && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < end_limit && bytes[i] != quote {
                    i += 1;
                }
                let val_end = i;
                if i < end_limit {
                    i += 1;
                }
                if name == attr_name {
                    return Some((val_start, val_end));
                }
            }
        }
    }
    None
}

fn sync_has_bibliography_attr(pref_xml: &str, has_bib: bool) -> (String, bool) {
    let desired = if has_bib { "1" } else { "0" };
    if let Some((tag_start, tag_end)) = find_style_start_tag_span(pref_xml) {
        let tag = &pref_xml[tag_start..tag_end];
        if let Some((rel_val_start, rel_val_end)) =
            find_attr_value_span_in_tag(tag, "hasBibliography")
        {
            let abs_start = tag_start + rel_val_start;
            let abs_end = tag_start + rel_val_end;
            if &pref_xml[abs_start..abs_end] == desired {
                return (pref_xml.to_string(), false);
            }
            let mut out = String::with_capacity(pref_xml.len());
            out.push_str(&pref_xml[..abs_start]);
            out.push_str(desired);
            out.push_str(&pref_xml[abs_end..]);
            return (out, true);
        }
        if has_bib {
            let ins = if tag.ends_with("/>") {
                tag_end - 2
            } else {
                tag_end - 1
            };
            let mut out = String::with_capacity(pref_xml.len() + 24);
            out.push_str(&pref_xml[..ins]);
            out.push_str(r#" hasBibliography="1""#);
            out.push_str(&pref_xml[ins..]);
            return (out, true);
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
        if contains_any_revision_tag(&xml[field.begin_run_span.start..instr_end]) {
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
        if contains_any_revision_tag(&xml[field.begin_run_span.start..sep_span.end]) {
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
        let field_slice = field.full_span.slice(xml);
        if field.in_revision || contains_any_revision_tag(field_slice) {
            warnings.push(format!(
                "{part_name}: EndNote field {} overlaps Track Changes; skipped structural repair",
                field.index
            ));
            return;
        }
        let run_style = extract_field_run_style(field.begin_run_span.slice(xml));
        let fld_rpr = RunBuilder::from_style("", &run_style).build_rpr_xml();
        let disp_run = RunBuilder::from_style(&display_text, &run_style).build_xml();
        if field_slice.trim_start().starts_with("<w:fldSimple") && field_slice.ends_with("/>") {
            patches.replace(
                ByteSpan {
                    start: field.full_span.end - 2,
                    end: field.full_span.end,
                },
                format!(">{disp_run}</w:fldSimple>"),
            );
            repaired.push(RepairedEndNoteField {
                part: part_name.to_string(),
                field_index: field.index,
                para_idx: field.para_idx,
                kind: "empty_display".to_string(),
                display_text,
            });
            return;
        }
        if !field_slice.trim_start().starts_with("<w:fldSimple")
            && field.begin_run_span.end > end_span.start
        {
            warnings.push(format!(
                "{part_name}: EndNote field {} has overlapping begin/end spans; skipped repair",
                field.index
            ));
            return;
        }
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
        if sep_span.end > end_span.start {
            warnings.push(format!(
                "{part_name}: EndNote field {} has overlapping separate/end spans; skipped display repair",
                field.index
            ));
            return;
        }
        let disp_span = ByteSpan {
            start: sep_span.end,
            end: end_span.start,
        };
        if contains_any_revision_tag(disp_span.slice(xml)) {
            warnings.push(format!(
                "{part_name}: EndNote field {} display runs overlap Track Changes; skipped display repair",
                field.index
            ));
            return;
        }
        let run_style = extract_field_run_style(field.full_span.slice(xml));
        let disp_run = RunBuilder::from_style(&display_text, &run_style).build_xml();
        if let Err(err) =
            patch_field_run_region(xml, disp_span, FieldRunKind::Display, &disp_run, patches)
        {
            warnings.push(format!(
                "{part_name}: EndNote field {} display repair failed ({err}); skipped",
                field.index
            ));
            return;
        }
        repaired.push(RepairedEndNoteField {
            part: part_name.to_string(),
            field_index: field.index,
            para_idx: field.para_idx,
            kind: "empty_display".to_string(),
            display_text,
        });
    }
}

fn is_endnote_boundary_tag(name: &str) -> bool {
    matches!(
        name,
        "w:ins"
            | "w:del"
            | "w:p"
            | "w:fldSimple"
            | "w:sdt"
            | "w:sdtContent"
            | "m:oMath"
            | "w:hyperlink"
            | "w:txbxContent"
            | "w:moveFrom"
            | "w:moveTo"
            | "w:smartTag"
            | "mc:AlternateContent"
            | "mc:Choice"
            | "mc:Fallback"
            | "w:customXml"
    )
}

fn find_unbalanced_endnote_run_end(
    xml: &str,
    from: usize,
    para_end: usize,
    target_tag: &str,
) -> usize {
    let slice = &xml[from..para_end.min(xml.len())];
    let mut reader = Reader::from_str(slice);
    reader.config_mut().trim_text(false);
    let mut last_end = from;
    let mut run_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut run_has_target = false;
    let mut run_has_fldchar = false;

    loop {
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(e) => e,
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Start(ref e) => {
                let qn = e.name();
                let name = qn.as_ref();
                if name == "mc:Fallback" && run_depth > 0 {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if name == "w:txbxContent" && run_depth > 0 {
                    txbx_depth += 1;
                    continue;
                }
                if txbx_depth > 0 {
                    continue;
                }
                match name {
                    "w:r" if run_depth == 0 => {
                        run_depth = 1;
                        run_has_target = false;
                        run_has_fldchar = false;
                    }
                    "w:r" => run_depth += 1,
                    t if run_depth == 1 && t == target_tag => run_has_target = true,
                    "w:fldChar" if run_depth == 1 => run_has_fldchar = true,
                    _ if run_depth == 0 && is_endnote_boundary_tag(name) => break,
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || txbx_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    t if run_depth == 1 && t == target_tag => run_has_target = true,
                    "w:fldChar" if run_depth == 1 => run_has_fldchar = true,
                    _ => {}
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                let name = qn.as_ref();
                if name == "mc:Fallback" && fallback_depth > 0 {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if name == "w:txbxContent" && txbx_depth > 0 {
                    txbx_depth = txbx_depth.saturating_sub(1);
                    continue;
                }
                if txbx_depth > 0 {
                    continue;
                }
                if name == "w:r" {
                    if run_depth == 1 {
                        run_depth = 0;
                        if run_has_target && !run_has_fldchar {
                            last_end = from + ev_end;
                        } else {
                            break;
                        }
                    } else {
                        run_depth = run_depth.saturating_sub(1);
                    }
                } else if run_depth == 0 && is_endnote_boundary_tag(name) {
                    break;
                }
            }
            _ => {}
        }
    }
    last_end
}

fn find_unbalanced_endnote_instr_end(xml: &str, from: usize, para_end: usize) -> usize {
    find_unbalanced_endnote_run_end(xml, from, para_end, "w:instrText")
}

fn find_unbalanced_endnote_display_end(xml: &str, from: usize, para_end: usize) -> usize {
    find_unbalanced_endnote_run_end(xml, from, para_end, "w:t")
}

#[derive(Debug, Clone)]
struct RevisionElemSpan {
    is_del: bool,
    is_empty: bool,
    open_span: ByteSpan,
    close_span: ByteSpan,
    outer_span: ByteSpan,
    inner_span: ByteSpan,
    open_tag: String,
    close_tag: String,
    depth: usize,
}

#[derive(Debug, Clone)]
struct WrappableZoteroField {
    field_index: usize,
    kind: CitationKind,
    para_idx: Option<usize>,
    end_para_idx: Option<usize>,
    full_span: ByteSpan,
    citation_id: Option<String>,
    snippet: String,
}

fn collect_revision_elements(xml: &str) -> Result<Vec<RevisionElemSpan>, CiteError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<(bool, ByteSpan, String, String, usize)> = Vec::new();
    let mut out = Vec::new();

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
            Event::Start(ref e) => {
                let qn = e.name();
                let name = qn.as_ref();
                if matches!(name, "w:ins" | "w:moveTo" | "w:del" | "w:moveFrom") {
                    let is_del = matches!(name, "w:del" | "w:moveFrom");
                    let open_span = ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    };
                    let open_tag = open_span.slice(xml).to_string();
                    let close_tag = format!("</{name}>");
                    let depth = stack.len();
                    stack.push((is_del, open_span, open_tag, close_tag, depth));
                }
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                let name = qn.as_ref();
                if matches!(name, "w:ins" | "w:moveTo" | "w:del" | "w:moveFrom") {
                    let is_del = matches!(name, "w:del" | "w:moveFrom");
                    let span = ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    };
                    out.push(RevisionElemSpan {
                        is_del,
                        is_empty: true,
                        open_span: span,
                        close_span: span,
                        outer_span: span,
                        inner_span: ByteSpan {
                            start: ev_end,
                            end: ev_end,
                        },
                        open_tag: span.slice(xml).to_string(),
                        close_tag: format!("</{name}>"),
                        depth: stack.len(),
                    });
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                let name = qn.as_ref();
                if matches!(name, "w:ins" | "w:moveTo" | "w:del" | "w:moveFrom")
                    && let Some((is_del, open_span, open_tag, close_tag, depth)) = stack.pop()
                {
                    let close_span = ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    };
                    out.push(RevisionElemSpan {
                        is_del,
                        is_empty: false,
                        open_span,
                        close_span,
                        outer_span: ByteSpan {
                            start: open_span.start,
                            end: close_span.end,
                        },
                        inner_span: ByteSpan {
                            start: open_span.end,
                            end: close_span.start,
                        },
                        open_tag,
                        close_tag,
                        depth,
                    });
                }
            }
            _ => {}
        }
    }

    out.sort_by_key(|r| (r.outer_span.start, r.depth));
    Ok(out)
}

pub(crate) fn is_balanced_xml_fragment(fragment: &str) -> bool {
    let mut reader = Reader::from_str(fragment);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => return depth == 0,
            Ok(Event::Start(_)) => depth += 1,
            Ok(Event::End(_)) => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            Ok(_) => {}
            Err(_) => return false,
        }
    }
}

pub(crate) fn contains_any_revision_tag(xml_fragment: &str) -> bool {
    let mut reader = Reader::from_str(xml_fragment);
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if matches!(
                    e.name().as_ref(),
                    "w:ins" | "w:del" | "w:moveFrom" | "w:moveTo"
                ) {
                    return true;
                }
            }
            Ok(Event::End(ref e)) => {
                if matches!(
                    e.name().as_ref(),
                    "w:ins" | "w:del" | "w:moveFrom" | "w:moveTo"
                ) {
                    return true;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    false
}

fn fragment_balanced_without_spans(
    xml: &str,
    start: usize,
    end: usize,
    skip_spans: &[ByteSpan],
) -> bool {
    if !skip_spans
        .iter()
        .any(|sp| sp.start >= start && sp.end <= end)
    {
        return is_balanced_xml_fragment(&xml[start..end]);
    }
    let mut buf = String::with_capacity(end.saturating_sub(start));
    let mut cursor = start;
    for sp in skip_spans {
        if sp.start >= cursor && sp.end <= end {
            buf.push_str(&xml[cursor..sp.start]);
            cursor = sp.end;
        }
    }
    buf.push_str(&xml[cursor..end]);
    is_balanced_xml_fragment(&buf)
}

fn spans_overlap(a: ByteSpan, b: ByteSpan) -> bool {
    a.start < b.end && b.start < a.end
}

fn zotero_field_payload_info(
    kind: CitationKind,
    instr: &str,
    fld_data: Option<&str>,
) -> (bool, Option<String>) {
    match kind {
        CitationKind::ZoteroItem => {
            let Some(raw_json) = extract_zotero_json_slice(instr) else {
                return (false, None);
            };
            let parsed = serde_json::from_str::<Value>(raw_json).ok().or_else(|| {
                let (san, _) = sanitize_zotero_json_rtf_escapes(raw_json);
                serde_json::from_str::<Value>(&san).ok()
            });
            match parsed {
                Some(val) => {
                    let cid = val
                        .get("citationID")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    (true, cid)
                }
                None => (false, None),
            }
        }
        CitationKind::ZoteroBibl => {
            let trimmed = instr.trim();
            if let Some(rest) = trimmed.strip_prefix("ADDIN ZOTERO_BIBL") {
                let rest = rest.trim();
                let cand = rest
                    .strip_suffix("CSL_BIBLIOGRAPHY")
                    .map(str::trim)
                    .unwrap_or(rest);
                if cand.starts_with('{') && serde_json::from_str::<Value>(cand).is_err() {
                    return (false, None);
                }
            }
            (true, None)
        }
        CitationKind::EndNoteCite => (validate_endnote_xml_payload(instr, fld_data).is_ok(), None),
        CitationKind::EndNoteReflist => (true, None),
        _ => (false, None),
    }
}

fn reopen_revision_tag_with_id(open_tag: &str, new_id: u64) -> String {
    let bytes = open_tag.as_bytes();
    let end_limit = if open_tag.ends_with("/>") {
        bytes.len().saturating_sub(2)
    } else if open_tag.ends_with('>') {
        bytes.len().saturating_sub(1)
    } else {
        return open_tag.to_string();
    };
    let mut i = open_tag
        .find(|c: char| c.is_ascii_whitespace())
        .unwrap_or(end_limit);
    while i < end_limit {
        while i < end_limit && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= end_limit {
            break;
        }
        let name_start = i;
        while i < end_limit && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = &open_tag[name_start..i];
        while i < end_limit && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < end_limit && bytes[i] == b'=' {
            i += 1;
            while i < end_limit && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < end_limit && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < end_limit && bytes[i] != quote {
                    i += 1;
                }
                let val_end = i;
                if i < end_limit {
                    i += 1;
                }
                if matches!(name, "w:id" | "id") {
                    return format!(
                        "{}{}{}",
                        &open_tag[..val_start],
                        new_id,
                        &open_tag[val_end..]
                    );
                }
            }
        }
    }
    format!(
        "{} w:id=\"{}\"{}",
        &open_tag[..end_limit],
        new_id,
        &open_tag[end_limit..]
    )
}

fn extract_revision_id_num(open_tag: &str) -> Option<u64> {
    let wrapped = if open_tag.trim_end().ends_with("/>") {
        open_tag.to_string()
    } else if let Some(space_or_gt) = open_tag.find(|c: char| c.is_ascii_whitespace() || c == '>') {
        let tag_name = open_tag[1..space_or_gt].trim_end_matches('/');
        format!("{open_tag}</{tag_name}>")
    } else {
        return None;
    };
    let mut reader = Reader::from_str(&wrapped);
    if let Ok(Event::Start(ref e) | Event::Empty(ref e)) = reader.read_event() {
        for attr in e.attributes().flatten() {
            if matches!(attr.key.as_ref(), "w:id" | "id")
                && let Ok(val) = wordx_span::decode_attr_value(&attr)
                && let Ok(num) = val.trim().parse::<u64>()
            {
                return Some(num);
            }
        }
    }
    None
}

fn unwrap_zotero_track_hazards_in_part(
    part_name: &str,
    xml: &str,
) -> Result<(Option<String>, UnwrapTrackHazardsReport), CiteError> {
    let index = DocumentIndex::parse(xml)?;
    let mut report = UnwrapTrackHazardsReport::default();

    let mut hazard_fields = Vec::new();
    for field in &index.fields {
        let kind = classify_instr(&field.instr_text);
        if !matches!(
            kind,
            CitationKind::ZoteroItem
                | CitationKind::ZoteroBibl
                | CitationKind::EndNoteCite
                | CitationKind::EndNoteReflist
        ) {
            continue;
        }
        let touches_internal = contains_any_revision_tag(field.full_span.slice(xml));
        if field.in_revision || touches_internal {
            hazard_fields.push((field, kind));
        }
    }

    if hazard_fields.is_empty() {
        return Ok((None, report));
    }

    let rev_elems = collect_revision_elements(xml)?;
    let max_seen_rev_id = rev_elems
        .iter()
        .filter_map(|r| extract_revision_id_num(&r.open_tag))
        .max()
        .unwrap_or(0)
        .max(index.revision_stats.max_id);
    let mut next_rev_id = max_seen_rev_id.saturating_add(1);
    let del_elems: Vec<&RevisionElemSpan> = rev_elems.iter().filter(|r| r.is_del).collect();
    let ins_elems: Vec<&RevisionElemSpan> = rev_elems.iter().filter(|r| !r.is_del).collect();

    let mut blocked_spans: Vec<ByteSpan> = Vec::new();
    let mut wrappable_fields: Vec<WrappableZoteroField> = Vec::new();

    for (field, kind) in hazard_fields {
        let snippet: String = field.display_text.chars().take(80).collect();
        let (payload_ok, citation_id) =
            zotero_field_payload_info(kind, &field.instr_text, field.fld_data.as_deref());

        if !field.balanced {
            let reason =
                "unbalanced field (<w:fldChar end/> missing); cannot safely unwrap Track Changes"
                    .to_string();
            report.warnings.push(format!(
                "{part_name}: {} field {} {reason}",
                kind.manager_name(),
                field.index
            ));
            report.unrecoverable.push(UnrecoverableTrackHazard {
                part: part_name.to_string(),
                field_index: field.index,
                kind,
                para_idx: field.para_idx,
                citation_id,
                reason,
                snippet,
            });
            blocked_spans.push(field.full_span);
            continue;
        }

        if del_elems
            .iter()
            .any(|del| spans_overlap(del.outer_span, field.full_span))
        {
            let reason =
                "citation overlaps <w:del> Track Changes; preserved untouched to avoid silently deleting user text"
                    .to_string();
            report.warnings.push(format!(
                "{part_name}: {} field {} {reason}",
                kind.manager_name(),
                field.index
            ));
            report.unrecoverable.push(UnrecoverableTrackHazard {
                part: part_name.to_string(),
                field_index: field.index,
                kind,
                para_idx: field.para_idx,
                citation_id,
                reason,
                snippet,
            });
            blocked_spans.push(field.full_span);
            continue;
        }

        if !payload_ok {
            let reason = format!(
                "{} field payload is corrupted/unparseable; skipped Track Changes unwrap",
                kind.manager_name()
            );
            report.warnings.push(format!(
                "{part_name}: {} field {} {reason}",
                kind.manager_name(),
                field.index
            ));
            report.unrecoverable.push(UnrecoverableTrackHazard {
                part: part_name.to_string(),
                field_index: field.index,
                kind,
                para_idx: field.para_idx,
                citation_id,
                reason,
                snippet,
            });
            blocked_spans.push(field.full_span);
            continue;
        }

        wrappable_fields.push(WrappableZoteroField {
            field_index: field.index,
            kind,
            para_idx: field.para_idx,
            end_para_idx: field.end_para_idx,
            full_span: field.full_span,
            citation_id,
            snippet,
        });
    }

    if wrappable_fields.is_empty() {
        return Ok((None, report));
    }

    let mut patches = PatchSet::new();
    let mut unwrapped_field_indices: HashSet<usize> = HashSet::new();
    let mut unwrapped_ins = vec![false; ins_elems.len()];

    for (ins_idx, ins) in ins_elems.iter().enumerate() {
        if ins.depth > 0 {
            let all_enclosing_unwrapped =
                ins_elems[..ins_idx].iter().enumerate().all(|(p_idx, p)| {
                    p.is_empty
                        || p.depth >= ins.depth
                        || !(p.outer_span.start <= ins.outer_span.start
                            && ins.outer_span.end <= p.outer_span.end)
                        || unwrapped_ins[p_idx]
                });
            if !all_enclosing_unwrapped {
                continue;
            }
        }

        if blocked_spans
            .iter()
            .any(|&b| spans_overlap(ins.outer_span, b))
        {
            continue;
        }

        let mut overlapping: Vec<&WrappableZoteroField> = wrappable_fields
            .iter()
            .filter(|f| spans_overlap(ins.outer_span, f.full_span))
            .collect();
        if overlapping.is_empty() {
            continue;
        }
        overlapping.sort_by_key(|f| f.full_span.start);

        if ins.is_empty {
            // Self-closing <w:ins .../> inside a run's <w:rPr> within a wrappable field.
            if overlapping.iter().any(|f| {
                f.full_span.start <= ins.outer_span.start && ins.outer_span.end <= f.full_span.end
            }) {
                patches.delete(ins.outer_span);
                for f in &overlapping {
                    unwrapped_field_indices.insert(f.field_index);
                }
                unwrapped_ins[ins_idx] = true;
            }
            continue;
        }

        // Case 1: <w:ins>...</w:ins> sits completely inside a single wrappable field.
        if overlapping.len() == 1 {
            let f = overlapping[0];
            if f.full_span.start <= ins.outer_span.start && ins.outer_span.end <= f.full_span.end {
                patches.delete(ins.open_span);
                patches.delete(ins.close_span);
                unwrapped_field_indices.insert(f.field_index);
                unwrapped_ins[ins_idx] = true;
                continue;
            }
        }

        // Case 2: Outermost <w:ins> encloses one or more wrappable fields cleanly.
        let all_enclosed = overlapping.iter().all(|f| {
            ins.inner_span.start <= f.full_span.start && f.full_span.end <= ins.inner_span.end
        });
        if all_enclosed {
            if ins.depth > 0 {
                // Nested <w:ins> inside an outer <w:ins> that was already unwrapped/split: strip inner wrapper.
                patches.delete(ins.open_span);
                patches.delete(ins.close_span);
                for f in &overlapping {
                    unwrapped_field_indices.insert(f.field_index);
                }
                unwrapped_ins[ins_idx] = true;
                continue;
            }

            let mut nested_skip_spans: Vec<ByteSpan> = Vec::new();
            for p in &ins_elems[ins_idx + 1..] {
                if !p.is_empty
                    && p.depth > ins.depth
                    && ins.inner_span.start <= p.outer_span.start
                    && p.outer_span.end <= ins.inner_span.end
                    && p.open_tag.starts_with("<w:ins")
                    && !blocked_spans
                        .iter()
                        .any(|&b| spans_overlap(p.outer_span, b))
                {
                    let mut p_has_overlap = false;
                    let mut p_all_enclosed = true;
                    for f in &wrappable_fields {
                        if spans_overlap(p.outer_span, f.full_span) {
                            p_has_overlap = true;
                            if !(p.inner_span.start <= f.full_span.start
                                && f.full_span.end <= p.inner_span.end)
                            {
                                p_all_enclosed = false;
                                break;
                            }
                        }
                    }
                    if p_has_overlap && p_all_enclosed {
                        nested_skip_spans.push(p.open_span);
                        nested_skip_spans.push(p.close_span);
                    }
                }
            }
            nested_skip_spans.sort_by_key(|s| (s.start, s.end));

            let mut segments_ok = true;
            let mut cursor = ins.inner_span.start;
            for f in &overlapping {
                if !fragment_balanced_without_spans(
                    xml,
                    cursor,
                    f.full_span.start,
                    &nested_skip_spans,
                ) || !fragment_balanced_without_spans(
                    xml,
                    f.full_span.start,
                    f.full_span.end,
                    &nested_skip_spans,
                ) {
                    segments_ok = false;
                    break;
                }
                cursor = f.full_span.end;
            }
            if segments_ok
                && !fragment_balanced_without_spans(
                    xml,
                    cursor,
                    ins.inner_span.end,
                    &nested_skip_spans,
                )
            {
                segments_ok = false;
            }

            if segments_ok {
                let mut cursor = ins.inner_span.start;
                for (idx, f) in overlapping.iter().enumerate() {
                    let before = &xml[cursor..f.full_span.start];
                    if idx == 0 {
                        if before.trim().is_empty() {
                            patches.delete(ins.open_span);
                        } else {
                            patches.insert_at(f.full_span.start, &ins.close_tag);
                        }
                    } else if !before.trim().is_empty() {
                        let reopened = reopen_revision_tag_with_id(&ins.open_tag, next_rev_id);
                        next_rev_id = next_rev_id.saturating_add(1);
                        patches.insert_at(cursor, reopened);
                        patches.insert_at(f.full_span.start, &ins.close_tag);
                    }
                    cursor = f.full_span.end;
                    unwrapped_field_indices.insert(f.field_index);
                }
                let after = &xml[cursor..ins.inner_span.end];
                if after.trim().is_empty() {
                    patches.delete(ins.close_span);
                } else {
                    let reopened = reopen_revision_tag_with_id(&ins.open_tag, next_rev_id);
                    next_rev_id = next_rev_id.saturating_add(1);
                    patches.insert_at(cursor, reopened);
                }
                unwrapped_ins[ins_idx] = true;
                continue;
            }
        }

        // Case 3: <w:ins> straddles the start or end boundary of a single-paragraph field.
        if overlapping.len() == 1 {
            let f = overlapping[0];
            if f.para_idx == f.end_para_idx {
                if ins.outer_span.start < f.full_span.start
                    && f.full_span.start < ins.inner_span.end
                    && ins.close_span.end <= f.full_span.end
                {
                    let before = &xml[ins.inner_span.start..f.full_span.start];
                    if is_balanced_xml_fragment(before)
                        && is_balanced_xml_fragment(&xml[f.full_span.start..ins.inner_span.end])
                        && is_balanced_xml_fragment(&xml[ins.close_span.end..f.full_span.end])
                    {
                        if before.trim().is_empty() {
                            patches.delete(ins.open_span);
                        } else {
                            patches.insert_at(f.full_span.start, &ins.close_tag);
                        }
                        patches.delete(ins.close_span);
                        unwrapped_field_indices.insert(f.field_index);
                        unwrapped_ins[ins_idx] = true;
                        continue;
                    }
                }
                if f.full_span.start <= ins.open_span.start
                    && ins.inner_span.start < f.full_span.end
                    && f.full_span.end < ins.outer_span.end
                {
                    let after = &xml[f.full_span.end..ins.inner_span.end];
                    if is_balanced_xml_fragment(&xml[f.full_span.start..ins.open_span.start])
                        && is_balanced_xml_fragment(&xml[ins.inner_span.start..f.full_span.end])
                        && is_balanced_xml_fragment(after)
                    {
                        patches.delete(ins.open_span);
                        if after.trim().is_empty() {
                            patches.delete(ins.close_span);
                        } else {
                            let reopened = reopen_revision_tag_with_id(&ins.open_tag, next_rev_id);
                            next_rev_id = next_rev_id.saturating_add(1);
                            patches.insert_at(f.full_span.end, reopened);
                        }
                        unwrapped_field_indices.insert(f.field_index);
                        unwrapped_ins[ins_idx] = true;
                        continue;
                    }
                }
            }
        }

        for f in overlapping {
            report.warnings.push(format!(
                "{part_name}: {} field {} crosses <w:ins> boundary across containers; skipped automatic unwrap",
                f.kind.manager_name(),
                f.field_index
            ));
        }
    }

    if patches.is_empty() {
        return Ok((None, report));
    }

    let updated = patches.apply(xml)?;
    verify_well_formed_xml(&updated)?;

    for f in wrappable_fields {
        if unwrapped_field_indices.contains(&f.field_index) {
            report.unwrapped.push(UnwrappedTrackHazard {
                part: part_name.to_string(),
                field_index: f.field_index,
                kind: f.kind,
                para_idx: f.para_idx,
                citation_id: f.citation_id,
                snippet: f.snippet,
            });
        }
    }

    report.modified = true;
    report.parts_modified.push(part_name.to_string());
    Ok((Some(updated), report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::{CitationAuditOptions, audit_citations_in_parts_with_options};
    use crate::backend::{BibEntry, ZoteroLiveBuilder, build_zotero_bib_field_xml};
    use crate::custom_props::{default_zotero_pref_xml, read_zotero_prefs};
    use crate::validate::validate_citations;
    use wordx_span::{RunStyle, escape_xml_text};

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

        let res = repair_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom),
            RepairOptions::default(),
        )
        .unwrap();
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

        let res = repair_citations_in_parts_with_options(
            &[
                ("word/document.xml", &doc),
                ("word/footnotes.xml", &footnotes),
            ],
            Some(&broken_custom),
            RepairOptions::default(),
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
        let audit = audit_citations_in_parts_with_options(
            &[
                ("word/document.xml", &doc),
                ("word/footnotes.xml", repaired_fn),
            ],
            Some(new_custom),
            None,
            None,
            CitationAuditOptions::default(),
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

        let res = repair_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            None,
            RepairOptions::default(),
        )
        .unwrap();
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

    #[test]
    fn unwraps_zotero_item_and_bibl_out_of_ins_preserving_json_bytes_and_tracked_prose() {
        let e1 = sample_entry("K1", "Smith", "2020");
        let f1 =
            ZoteroLiveBuilder::build_field_xml("cidWrap1", &[e1], "(Smith, 2020)", false).unwrap();
        let bib = build_zotero_bib_field_xml(&RunStyle::default());

        // f1 wrapped in <w:ins> with surrounding tracked prose; bib wrapped alone in <w:ins>
        let doc = wrap_doc(&format!(
            concat!(
                r#"<w:p><w:ins w:id="10" w:author="Reviewer" w:date="2026-01-01T00:00:00Z">"#,
                r#"<w:r><w:t xml:space="preserve">Tracked lead </w:t></w:r>"#,
                r#"{f1}"#,
                r#"<w:r><w:t xml:space="preserve"> tracked tail.</w:t></w:r>"#,
                r#"</w:ins></w:p>"#,
                r#"<w:p><w:ins w:id="11" w:author="Reviewer" w:date="2026-01-01T00:00:00Z">{bib}</w:ins></w:p>"#,
            ),
            f1 = f1,
            bib = bib,
        ));

        let (updated_opt, report) =
            unwrap_zotero_track_hazards_in_part("word/document.xml", &doc).unwrap();
        assert!(report.modified);
        let updated_doc_xml = updated_opt.unwrap();
        assert_eq!(report.unwrapped.len(), 2);
        assert!(report.unrecoverable.is_empty());

        // CSL JSON and exact field XML bytes must be preserved 100% verbatim
        assert!(updated_doc_xml.contains(&f1));
        assert!(updated_doc_xml.contains(&bib));
        // User's tracked prose must still remain inside <w:ins>
        assert!(updated_doc_xml.contains("Tracked lead "));
        assert!(updated_doc_xml.contains(" tracked tail."));

        let idx_after = DocumentIndex::parse(&updated_doc_xml).unwrap();
        assert!(validate_citations(&updated_doc_xml, &idx_after).is_ok());
        assert!(idx_after.fields.iter().all(|f| !f.in_revision));
        assert!(
            idx_after
                .fields
                .iter()
                .all(|f| !contains_any_revision_tag(f.full_span.slice(&updated_doc_xml)))
        );
        // Zero remaining Zotero Track Changes hazards in audit!
        let (custom, _) = ensure_zotero_prefs(None, None, "sess_unwrap").unwrap();
        let custom_bib = custom
            .replace(r#"hasBibliography="0""#, r#"hasBibliography="1""#)
            .replace(
                "hasBibliography=&quot;0&quot;",
                "hasBibliography=&quot;1&quot;",
            );
        let audit = audit_citations_in_parts_with_options(
            &[("word/document.xml", &updated_doc_xml)],
            Some(&custom_bib),
            None,
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        assert!(
            audit.track_changes_hazards.is_empty(),
            "unexpected track hazards after unwrap: {:?}",
            audit.track_changes_hazards
        );

        // Idempotent zero-touch on second run
        let (updated_opt2, report2) =
            unwrap_zotero_track_hazards_in_part("word/document.xml", &updated_doc_xml).unwrap();
        assert!(!report2.modified);
        assert!(updated_opt2.is_none());
    }

    #[test]
    fn reports_unrecoverable_del_citations_without_deleting_and_is_zero_touch() {
        let e1 = sample_entry("KDEL", "Lee", "2021");
        let f_del =
            ZoteroLiveBuilder::build_field_xml("cidDel1", &[e1], "(Lee, 2021)", false).unwrap();
        let doc = wrap_doc(&format!(
            r#"<w:p><w:r><w:t>Keep me </w:t></w:r><w:del w:id="20" w:author="Ed" w:date="2026-01-01T00:00:00Z">{f_del}</w:del></w:p>"#
        ));

        let (updated_opt, report) =
            unwrap_zotero_track_hazards_in_part("word/document.xml", &doc).unwrap();
        assert!(!report.modified);
        assert!(updated_opt.is_none());
        assert!(report.unwrapped.is_empty());
        assert_eq!(report.unrecoverable.len(), 1);
        assert_eq!(
            report.unrecoverable[0].citation_id.as_deref(),
            Some("cidDel1")
        );

        // repair_citations_in_parts_with_options with unwrap_track_hazards=true must also stay zero-touch
        let (custom, _) = ensure_zotero_prefs(None, None, "sess_del").unwrap();
        let rep_res = repair_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom),
            RepairOptions {
                unwrap_track_hazards: true,
            },
        )
        .unwrap();
        assert!(rep_res.updated_parts.is_empty());
        assert_eq!(rep_res.report.unrecoverable_track_hazards.len(), 1);
    }

    #[test]
    fn repair_with_options_unwraps_ins_nested_inside_field_and_reports_modified_locks() {
        let e1 = sample_entry("KINS", "Chen", "2022");
        let f_clean =
            ZoteroLiveBuilder::build_field_xml("cidInsIn", &[e1], "(Chen, 2022)", false).unwrap();
        let clean_doc = wrap_doc(&format!("<w:p>{f_clean}</w:p>"));
        let idx_clean = DocumentIndex::parse(&clean_doc).unwrap();
        let sep_end = idx_clean.fields[0].separate_run_span.unwrap().end;
        let end_start = idx_clean.fields[0].end_run_span.unwrap().start;
        let doc = format!(
            r#"{}<w:ins w:id="30" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>(Chen, 2022, manually edited)</w:t></w:r></w:ins>{}"#,
            &clean_doc[..sep_end],
            &clean_doc[end_start..]
        );
        assert!(doc.contains("manually edited"));
        let (custom, _) = ensure_zotero_prefs(None, None, "sess_opt").unwrap();

        // Default options: unwrap_track_hazards == false -> does NOT unwrap <w:ins>
        let default_res = repair_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom),
            RepairOptions::default(),
        )
        .unwrap();
        assert!(default_res.report.unwrapped_track_hazards.is_empty());
        assert_eq!(default_res.report.modified_lock_count, 1);
        assert_eq!(default_res.report.modified_lock_citations.len(), 1);

        // With unwrap_track_hazards == true -> lifts field out of <w:ins>, then normalizes display run
        let opt_res = repair_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom),
            RepairOptions {
                unwrap_track_hazards: true,
            },
        )
        .unwrap();
        assert_eq!(opt_res.report.unwrapped_track_hazards.len(), 1);
        assert_eq!(opt_res.report.modified_lock_count, 1);
        assert_eq!(opt_res.report.display_runs_normalized.len(), 1);
        assert_eq!(opt_res.report.parts_modified, vec!["word/document.xml"]);

        let repaired_doc = &opt_res.updated_parts[0].1;
        let idx_after = DocumentIndex::parse(repaired_doc).unwrap();
        assert!(validate_citations(repaired_doc, &idx_after).is_ok());
        assert!(idx_after.fields.iter().all(|f| !f.in_revision));
        assert!(
            idx_after
                .fields
                .iter()
                .all(|f| !contains_any_revision_tag(f.full_span.slice(repaired_doc)))
        );
    }

    #[test]
    fn repairs_simple_zotero_and_self_closing_endnote_fldsimple_fields_without_panic() {
        let zot_payload = json!({
            "citationID": "cidSimple1",
            "properties": {
                "formattedCitation": "(Smith, 2020)",
                "plainCitation": "(Smith, 2020)"
            },
            "citationItems": [{
                "id": "http://zotero.org/users/99/items/K1",
                "uris": ["http://zotero.org/users/99/items/K1"],
                "itemData": {
                    "id": "http://zotero.org/users/99/items/K1",
                    "type": "article-journal",
                    "title": "Simple Field Study",
                    "author": [{ "family": "Smith" }],
                    "issued": { "date-parts": [[2020]] }
                }
            }]
        })
        .to_string();
        let zot_instr = format!(
            " ADDIN ZOTERO_ITEM CSL_CITATION {} ",
            zot_payload.replace('"', "&quot;")
        );
        let en_instr = " ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Taylor&lt;/Author&gt;&lt;Year&gt;2023&lt;/Year&gt;&lt;RecNum&gt;77&lt;/RecNum&gt;&lt;DisplayText&gt;(Taylor, 2023)&lt;/DisplayText&gt;&lt;/Cite&gt;&lt;/EndNote&gt; ";

        let doc = wrap_doc(&format!(
            concat!(
                r#"<w:p><w:r><w:t xml:space="preserve">Zotero simple: </w:t></w:r>"#,
                r#"<w:fldSimple w:instr="{zot_instr}"><w:r><w:t>stale</w:t></w:r></w:fldSimple></w:p>"#,
                r#"<w:p><w:r><w:t xml:space="preserve">EndNote self-closing: </w:t></w:r>"#,
                r#"<w:fldSimple w:instr="{en_instr}"/></w:p>"#,
            ),
            zot_instr = zot_instr,
            en_instr = en_instr,
        ));
        let (custom, _) = ensure_zotero_prefs(None, None, "sess_fldsimple").unwrap();

        let res = repair_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom),
            RepairOptions::default(),
        )
        .unwrap();
        assert_eq!(res.report.display_runs_normalized.len(), 1);
        assert_eq!(res.report.endnote_fields_repaired.len(), 1);
        assert_eq!(
            res.report.endnote_fields_repaired[0].display_text,
            "(Taylor, 2023)"
        );

        let repaired_doc = &res.updated_parts[0].1;
        verify_well_formed_xml(repaired_doc).unwrap();
        // Self-closing EndNote fldSimple expanded into <w:fldSimple ...><w:r>...</w:r></w:fldSimple>
        // without injecting an orphaned <w:fldChar w:fldCharType="separate"/> before it.
        assert!(repaired_doc.contains("</w:fldSimple>"));
        assert_eq!(
            repaired_doc.matches(r#"w:fldCharType="begin""#).count(),
            repaired_doc.matches(r#"w:fldCharType="separate""#).count()
        );
        assert_eq!(
            repaired_doc.matches(r#"w:fldCharType="begin""#).count(),
            repaired_doc.matches(r#"w:fldCharType="end""#).count()
        );

        let idx_after = DocumentIndex::parse(repaired_doc).unwrap();
        assert_eq!(idx_after.fields.len(), 2);
        assert_eq!(idx_after.fields[0].display_text, "(Smith, 2020)");
        assert_eq!(idx_after.fields[1].display_text, "(Taylor, 2023)");
        assert!(validate_citations(repaired_doc, &idx_after).is_ok());
    }

    #[test]
    fn unwraps_endnote_track_changes_hazards_and_guards_del_or_corrupt() {
        let en_valid = concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Lee&lt;/Author&gt;&lt;Year&gt;2023&lt;/Year&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>(Lee, 2023)</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        );
        let en_bib = concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText> ADDIN EN.REFLIST </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>Lee (2023)</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        );
        let en_corrupt = concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText> ADDIN EN.CITE CORRUPT_NON_XML </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>(Bad)</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        );

        let doc = wrap_doc(&format!(
            concat!(
                r#"<w:p><w:ins w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z">{en_valid}</w:ins></w:p>"#,
                r#"<w:p><w:del w:id="2" w:author="Ed" w:date="2026-01-01T00:00:00Z">{en_valid}</w:del></w:p>"#,
                r#"<w:p><w:ins w:id="3" w:author="Ed" w:date="2026-01-01T00:00:00Z">{en_corrupt}</w:ins></w:p>"#,
                r#"<w:p><w:ins w:id="4" w:author="Ed" w:date="2026-01-01T00:00:00Z">{en_bib}</w:ins></w:p>"#,
            ),
            en_valid = en_valid,
            en_corrupt = en_corrupt,
            en_bib = en_bib,
        ));

        let (updated_opt, report) =
            unwrap_zotero_track_hazards_in_part("word/document.xml", &doc).unwrap();
        assert!(report.modified);
        let updated_doc_xml = updated_opt.unwrap();
        assert_eq!(report.unwrapped.len(), 2);
        assert_eq!(report.unwrapped[0].kind, CitationKind::EndNoteCite);
        assert_eq!(report.unwrapped[1].kind, CitationKind::EndNoteReflist);
        assert_eq!(report.unrecoverable.len(), 2);

        let audit_after = audit_citations_in_parts_with_options(
            &[("word/document.xml", &updated_doc_xml)],
            None,
            None,
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        // Only the <w:del> and corrupt fields retain track hazards.
        assert_eq!(audit_after.track_changes_hazards.len(), 2);
    }

    #[test]
    fn repair_citations_preserves_interleaved_comments_and_bookmarks() {
        let e1 = sample_entry("K1", "Smith", "2020");
        let e2 = sample_entry("K2", "Taylor", "2022");
        let e3 = sample_entry("K3", "Chen", "2023");

        let field_rpr = RunBuilder::from_style("", &RunStyle::default()).build_rpr_xml();
        let begin_marker = format!(r#"<w:r>{field_rpr}<w:fldChar w:fldCharType="begin"/></w:r>"#);
        let sep_marker = format!(r#"<w:r>{field_rpr}<w:fldChar w:fldCharType="separate"/></w:r>"#);
        let end_marker = format!(r#"<w:r>{field_rpr}<w:fldChar w:fldCharType="end"/></w:r>"#);

        // Anchor field so dupID gets reassigned on f_rtf_dup_disp.
        let f_anchor =
            ZoteroLiveBuilder::build_field_xml("dupCid1", &[e1.clone()], "1", true).unwrap();

        // 1. Separated complex field needing RTF escape repair, ID reassignment, and display normalization.
        let f_rtf_dup_disp = ZoteroLiveBuilder::build_field_xml("dupCid1", &[e1], "1", true)
            .unwrap()
            .replace(r"\\super", r"\super")
            .replace(r"\\nosupersub", r"\nosupersub")
            .replace("<w:t>1</w:t>", "<w:t>stale</w:t>")
            .replacen(
                &begin_marker,
                &format!(r#"{begin_marker}<w:commentRangeStart w:id="7"/><w:bookmarkStart w:id="1" w:name="_RefInstr"/>"#),
                1,
            )
            .replacen(
                &sep_marker,
                &format!(r#"<w:commentRangeEnd w:id="7"/><w:r><w:commentReference w:id="7"/></w:r>{sep_marker}<w:commentRangeStart w:id="8"/>"#),
                1,
            )
            .replacen(
                &end_marker,
                &format!(r#"<w:bookmarkEnd w:id="1"/><w:commentRangeEnd w:id="8"/><w:r><w:commentReference w:id="8"/></w:r>{end_marker}"#),
                1,
            );

        // 2. Separated complex field with missing plainCitation/formattedCitation (props_need_backfill).
        let backfill_payload = json!({
            "citationID": "cidBackfill1",
            "properties": { "noteIndex": 0 },
            "citationItems": [{
                "id": e2.uri,
                "uris": [e2.uri],
                "itemData": e2.csl_json
            }]
        })
        .to_string();
        let f_backfill = format!(
            concat!(
                r#"{begin}"#,
                r#"<w:commentRangeStart w:id="9"/>"#,
                r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {json} </w:instrText></w:r>"#,
                r#"{sep}"#,
                r#"<w:bookmarkStart w:id="2" w:name="_RefBackfill"/>"#,
                r#"<w:r><w:t></w:t></w:r>"#,
                r#"<w:bookmarkEnd w:id="2"/>"#,
                r#"<w:commentRangeEnd w:id="9"/>"#,
                r#"<w:r><w:commentReference w:id="9"/></w:r>"#,
                r#"{end}"#,
            ),
            begin = begin_marker,
            json = escape_xml_text(&backfill_payload),
            sep = sep_marker,
            end = end_marker,
        );

        // 3. Simple <w:fldSimple> field with interleaved comment & bookmark markers.
        let simple_payload = json!({
            "citationID": "cidSimpleMk",
            "properties": {
                "formattedCitation": "(Chen, 2023)",
                "plainCitation": "(Chen, 2023)"
            },
            "citationItems": [{
                "id": e3.uri,
                "uris": [e3.uri],
                "itemData": e3.csl_json
            }]
        })
        .to_string();
        let simple_instr = format!(
            " ADDIN ZOTERO_ITEM CSL_CITATION {} ",
            simple_payload.replace('"', "&quot;")
        );
        let f_simple = format!(
            concat!(
                r#"<w:fldSimple w:instr="{instr}">"#,
                r#"<w:commentRangeStart w:id="10"/>"#,
                r#"<w:bookmarkStart w:id="3" w:name="_RefSimple"/>"#,
                r#"<w:r><w:t>stale</w:t></w:r>"#,
                r#"<w:bookmarkEnd w:id="3"/>"#,
                r#"<w:commentRangeEnd w:id="10"/>"#,
                r#"<w:r><w:commentReference w:id="10"/></w:r>"#,
                r#"</w:fldSimple>"#,
            ),
            instr = simple_instr,
        );

        let doc = wrap_doc(&format!(
            "<w:p>{f_anchor}<w:r><w:t xml:space=\"preserve\"> </w:t></w:r>{f_rtf_dup_disp}<w:r><w:t xml:space=\"preserve\"> </w:t></w:r>{f_backfill}<w:r><w:t xml:space=\"preserve\"> </w:t></w:r>{f_simple}</w:p>"
        ));
        let (custom, _) = ensure_zotero_prefs(None, None, "sess_markers").unwrap();

        let res = repair_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom),
            RepairOptions::default(),
        )
        .unwrap();

        assert_eq!(res.report.rtf_escapes_repaired.len(), 1);
        assert_eq!(res.report.citation_ids_reassigned.len(), 1);
        assert_eq!(res.report.display_runs_normalized.len(), 3);

        let repaired_doc = &res.updated_parts[0].1;
        verify_well_formed_xml(repaired_doc).unwrap();
        let idx_after = DocumentIndex::parse(repaired_doc).unwrap();
        assert!(validate_citations(repaired_doc, &idx_after).is_ok());
        assert_eq!(idx_after.fields.len(), 4);
        assert_eq!(idx_after.fields[1].display_text, "1");
        assert_eq!(idx_after.fields[2].display_text, "(Taylor, 2022)");
        assert_eq!(idx_after.fields[3].display_text, "(Chen, 2023)");

        for expected_marker in [
            r#"<w:commentRangeStart w:id="7"/>"#,
            r#"<w:commentRangeEnd w:id="7"/>"#,
            r#"<w:commentReference w:id="7"/>"#,
            r#"<w:commentRangeStart w:id="8"/>"#,
            r#"<w:commentRangeEnd w:id="8"/>"#,
            r#"<w:commentReference w:id="8"/>"#,
            r#"<w:commentRangeStart w:id="9"/>"#,
            r#"<w:commentRangeEnd w:id="9"/>"#,
            r#"<w:commentReference w:id="9"/>"#,
            r#"<w:commentRangeStart w:id="10"/>"#,
            r#"<w:commentRangeEnd w:id="10"/>"#,
            r#"<w:commentReference w:id="10"/>"#,
            r#"<w:bookmarkStart w:id="1" w:name="_RefInstr"/>"#,
            r#"<w:bookmarkEnd w:id="1"/>"#,
            r#"<w:bookmarkStart w:id="2" w:name="_RefBackfill"/>"#,
            r#"<w:bookmarkEnd w:id="2"/>"#,
            r#"<w:bookmarkStart w:id="3" w:name="_RefSimple"/>"#,
            r#"<w:bookmarkEnd w:id="3"/>"#,
        ] {
            assert!(
                repaired_doc.contains(expected_marker),
                "missing preserved marker {expected_marker} in {repaired_doc}"
            );
        }
    }

    #[test]
    fn sanitizes_single_backslash_rtf_commands_without_xml_control_chars() {
        let broken = concat!(
            r#"{"citationID":"cidRtf1","properties":{"formattedCitation":"#,
            r#""{\b Bold\b0{} \f0\fs24 Smith\rquote s\tab\u8217?\u24352?\nosupersub{}}""#,
            r#"},"citationItems":[]}"#,
        );
        let (sanitized, fixed) = sanitize_zotero_json_rtf_escapes(broken);
        assert!(
            fixed >= 8,
            "expected all RTF escapes fixed, got {fixed}: {sanitized}"
        );

        let parsed: Value = serde_json::from_str(&sanitized).unwrap();
        let fmt = parsed["properties"]["formattedCitation"].as_str().unwrap();
        assert!(!fmt.contains('\x08'), "0x08 control char leaked: {fmt:?}");
        assert!(!fmt.contains('\x0c'), "0x0C control char leaked: {fmt:?}");
        assert!(!fmt.contains('\r'), "raw CR leaked from \\rquote: {fmt:?}");
        assert!(!fmt.contains('\t'), "raw TAB leaked from \\tab: {fmt:?}");
        assert!(
            !fmt.contains('\u{8217}'),
            "U+8217 leaked from decimal \\u8217?: {fmt:?}"
        );
        assert_eq!(
            fmt,
            r"{\b Bold\b0{} \f0\fs24 Smith\rquote s\tab\u8217?\u24352?\nosupersub{}}"
        );

        // Valid JSON escapes and already-escaped RTF sequences must stay untouched.
        let valid = concat!(
            r#"{"a":"line1\nnext\r\n\tcol\"q\"\\b\/x\u00e9\u2019 1\u20133","#,
            r#""b":"\\b bold\\b0 \\f0 \\rquote \\tab \\u8217?"}"#,
        );
        let (valid_out, valid_fixed) = sanitize_zotero_json_rtf_escapes(valid);
        assert_eq!(valid_fixed, 0);
        assert_eq!(valid_out, valid);
        let valid_parsed: Value = serde_json::from_str(&valid_out).unwrap();
        assert_eq!(
            valid_parsed["a"].as_str().unwrap(),
            "line1\nnext\r\n\tcol\"q\"\\b/x\u{00e9}\u{2019} 1\u{2013}3"
        );

        // End-to-end XML repair must not emit 0x08/0x0C into <w:t> or <w:instrText>.
        let broken_instr = format!(
            r#" ADDIN ZOTERO_ITEM CSL_CITATION {} "#,
            escape_xml_text(broken)
        );
        let doc = wrap_doc(&format!(
            concat!(
                r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                r#"<w:r><w:instrText xml:space="preserve">{instr}</w:instrText></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
                r#"<w:r><w:t></w:t></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            ),
            instr = broken_instr
        ));
        let (custom, _) = ensure_zotero_prefs(None, None, "sess_rtf_ctrl").unwrap();
        let res = repair_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom),
            RepairOptions::default(),
        )
        .unwrap();
        assert_eq!(res.report.rtf_escapes_repaired.len(), 1);
        let repaired_doc = &res.updated_parts[0].1;
        assert!(!repaired_doc.contains('\x08'));
        assert!(!repaired_doc.contains('\x0c'));
        verify_well_formed_xml(repaired_doc).unwrap();
        let idx_after = DocumentIndex::parse(repaired_doc).unwrap();
        assert!(validate_citations(repaired_doc, &idx_after).is_ok());
    }

    #[test]
    fn skips_nested_ins_when_enclosing_outer_ins_is_blocked_or_unsplit() {
        let e1 = sample_entry("K1", "Smith", "2020");
        let e2 = sample_entry("K2", "Lee", "2021");
        let f_good =
            ZoteroLiveBuilder::build_field_xml("cidGood1", &[e1], "(Smith, 2020)", false).unwrap();
        let f_del =
            ZoteroLiveBuilder::build_field_xml("cidDel2", &[e2], "(Lee, 2021)", false).unwrap();

        // Case A: outer <w:ins> wraps both a <w:del> citation (blocked) and a nested <w:ins> around f_good.
        let doc_blocked = wrap_doc(&format!(
            concat!(
                r#"<w:p><w:ins w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z">"#,
                r#"<w:ins w:id="2" w:author="Ed" w:date="2026-01-01T00:00:00Z">{f_good}</w:ins>"#,
                r#"<w:del w:id="3" w:author="Ed" w:date="2026-01-01T00:00:00Z">{f_del}</w:del>"#,
                r#"</w:ins></w:p>"#,
            ),
            f_good = f_good,
            f_del = f_del,
        ));
        let (updated_blocked, report_blocked) =
            unwrap_zotero_track_hazards_in_part("word/document.xml", &doc_blocked).unwrap();
        assert!(!report_blocked.modified);
        assert!(updated_blocked.is_none());
        assert!(report_blocked.unwrapped.is_empty());

        // Case B: outer <w:ins> encloses nested <w:ins>{f_good}</w:ins> AND straddles a multi-paragraph field.
        let multi_para = format!(
            concat!(
                r#"<w:p><w:ins w:id="10" w:author="Ed" w:date="2026-01-01T00:00:00Z">"#,
                r#"<w:ins w:id="11" w:author="Ed" w:date="2026-01-01T00:00:00Z">{f_good}</w:ins>"#,
                r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {{"citationID":"cidMulti","citationItems":[]}} </w:instrText></w:r>"#,
                r#"</w:ins></w:p>"#,
                r#"<w:p><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(Multi)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            ),
            f_good = f_good,
        );
        let doc_unsplit = wrap_doc(&multi_para);
        let (updated_unsplit, report_unsplit) =
            unwrap_zotero_track_hazards_in_part("word/document.xml", &doc_unsplit).unwrap();
        assert!(!report_unsplit.modified);
        assert!(updated_unsplit.is_none());
        assert!(report_unsplit.unwrapped.is_empty());

        // Case C: when enclosing outer <w:ins> IS cleanly split, nested <w:ins> IS unwrapped.
        let doc_clean = wrap_doc(&format!(
            concat!(
                r#"<w:p><w:ins w:id="20" w:author="Ed" w:date="2026-01-01T00:00:00Z">"#,
                r#"<w:r><w:t xml:space="preserve">Lead </w:t></w:r>"#,
                r#"<w:ins w:id="21" w:author="Ed" w:date="2026-01-01T00:00:00Z">{f_good}</w:ins>"#,
                r#"<w:r><w:t xml:space="preserve"> tail</w:t></w:r>"#,
                r#"</w:ins></w:p>"#,
            ),
            f_good = f_good,
        ));
        let (updated_clean, report_clean) =
            unwrap_zotero_track_hazards_in_part("word/document.xml", &doc_clean).unwrap();
        assert!(report_clean.modified);
        let updated_clean = updated_clean.unwrap();
        assert_eq!(report_clean.unwrapped.len(), 1);
        let idx_clean = DocumentIndex::parse(&updated_clean).unwrap();
        assert!(idx_clean.fields.iter().all(|f| !f.in_revision));
        assert!(validate_citations(&updated_clean, &idx_clean).is_ok());
    }

    #[test]
    fn syncs_single_quoted_has_bibliography_attr_without_duplication() {
        let single_zero = "<data data-version='3' zotero-version='7.0'><session id='s1'/><style id='http://www.zotero.org/styles/nature' hasBibliography='0'/></data>";
        let (to_one, changed1) = sync_has_bibliography_attr(single_zero, true);
        assert!(changed1);
        assert_eq!(to_one.matches("hasBibliography").count(), 1);
        assert!(to_one.contains("hasBibliography='1'"));
        verify_well_formed_xml(&to_one).unwrap();

        let (still_one, changed2) = sync_has_bibliography_attr(&to_one, true);
        assert!(!changed2);
        assert_eq!(still_one, to_one);

        let (back_to_zero, changed3) = sync_has_bibliography_attr(&to_one, false);
        assert!(changed3);
        assert_eq!(back_to_zero.matches("hasBibliography").count(), 1);
        assert!(back_to_zero.contains("hasBibliography='0'"));
        verify_well_formed_xml(&back_to_zero).unwrap();

        // End-to-end via repair_citations_in_parts_with_options with single-quoted ZOTERO_PREF_1
        let e1 = sample_entry("K1", "Smith", "2020");
        let f1 = ZoteroLiveBuilder::build_field_xml("cidSingleQ", &[e1], "1", false).unwrap();
        let bib = build_zotero_bib_field_xml(&RunStyle::default());
        let doc = wrap_doc(&format!("<w:p>{f1}</w:p><w:p>{bib}</w:p>"));
        let custom = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">"#,
                r#"<property fmtid="{{D5CDD505-2E9C-101B-9397-08002B2CF9AE}}" pid="2" name="ZOTERO_PREF_1"><vt:lpwstr>{}</vt:lpwstr></property>"#,
                r#"</Properties>"#,
            ),
            escape_xml_text(single_zero)
        );
        let res = repair_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom),
            RepairOptions::default(),
        )
        .unwrap();
        let new_custom = res.updated_custom_xml.as_deref().unwrap();
        let parsed = read_zotero_prefs(Some(new_custom)).unwrap().unwrap();
        assert_eq!(parsed.has_bibliography, Some(true));
        assert_eq!(
            res.report
                .prefs_repaired
                .as_ref()
                .unwrap()
                .has_bibliography_updated,
            Some((false, true))
        );
        assert!(!new_custom.contains("hasBibliography='0'"));
    }

    #[test]
    fn unwrap_track_hazards_allocates_unique_revision_ids_on_single_and_multi_field_splits() {
        let e1 = sample_entry("K1", "Smith", "2020");
        let e2 = sample_entry("K2", "Lee", "2021");
        let f1 = ZoteroLiveBuilder::build_field_xml("citSplit1", &[e1], "[1]", false).unwrap();
        let f2 = ZoteroLiveBuilder::build_field_xml("citSplit2", &[e2], "[2]", false).unwrap();

        let doc = wrap_doc(&format!(
            concat!(
                r#"<w:p><w:ins w:id="5" w:author="Alice" w:date="2026-01-01T00:00:00Z">"#,
                r#"<w:r><w:t xml:space="preserve">Before </w:t></w:r>{f1}<w:r><w:t xml:space="preserve"> mid </w:t></w:r>{f2}<w:r><w:t xml:space="preserve"> after</w:t></w:r>"#,
                r#"</w:ins></w:p>"#,
                r#"<w:p><w:moveTo w:id="8" w:author="Alice" w:date="2026-01-01T00:00:00Z">"#,
                r#"<w:r><w:t xml:space="preserve">Lead </w:t></w:r>{f1}<w:r><w:t xml:space="preserve"> tail</w:t></w:r>"#,
                r#"</w:moveTo></w:p>"#,
            ),
            f1 = f1,
            f2 = f2,
        ));

        let res = repair_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            None,
            RepairOptions {
                unwrap_track_hazards: true,
            },
        )
        .unwrap();
        let updated = &res.updated_parts[0].1;
        verify_well_formed_xml(updated).unwrap();
        assert_eq!(updated.matches(r#"<w:ins w:id="5""#).count(), 1);
        assert_eq!(updated.matches(r#"<w:ins w:id="9""#).count(), 1);
        assert_eq!(updated.matches(r#"<w:ins w:id="10""#).count(), 1);
        assert_eq!(updated.matches(r#"<w:moveTo w:id="8""#).count(), 1);
        assert_eq!(updated.matches(r#"<w:moveTo w:id="11""#).count(), 1);

        let idx = DocumentIndex::parse(updated).unwrap();
        assert!(
            idx.revision_stats.duplicate_rev_ids.is_empty(),
            "unexpected duplicate revision IDs: {:?}",
            idx.revision_stats.duplicate_rev_ids
        );
        assert!(idx.fields.iter().all(|f| !f.in_revision));
        assert!(validate_citations(updated, &idx).is_ok());

        // Case 3 tail-straddle split also produces unique revision IDs.
        let tail_straddle = wrap_doc(concat!(
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"citTail","citationItems":[]} </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:ins w:id="4" w:author="Bob" w:date="2026-01-01T00:00:00Z"><w:r><w:t>[1]</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t xml:space="preserve"> tail</w:t></w:r></w:ins></w:p>"#,
        ));
        let (tail_opt, tail_rep) =
            unwrap_zotero_track_hazards_in_part("word/document.xml", &tail_straddle).unwrap();
        assert!(tail_rep.modified);
        let tail_updated = tail_opt.unwrap();
        verify_well_formed_xml(&tail_updated).unwrap();
        let tail_idx = DocumentIndex::parse(&tail_updated).unwrap();
        assert!(tail_idx.revision_stats.duplicate_rev_ids.is_empty());
        assert!(tail_idx.fields.iter().all(|f| !f.in_revision));
    }
}
