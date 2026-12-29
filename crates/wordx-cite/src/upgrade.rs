use std::collections::{HashMap, HashSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wordx_span::{
    ByteSpan, DocumentIndex, EditableCluster, InsWrapperInfo, PatchSet, escape_xml_text,
    extract_editable_clusters_with_context, extract_para_style_template, space_preserve_attr,
};

use crate::CiteError;
use crate::backend::{
    BibEntry, CitationItemSpec, ResolvedCitationItem, ZoteroLiveBuilder, generate_citation_id,
    resolved_item_to_citation_item,
};
use crate::bib_sync::format_author_year_items;
use crate::endnote::{extract_4digit_year, strip_doi_prefix};

/// A single temporary citation marker replaced with a live Zotero field.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpgradedTempCitation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    pub para_idx: usize,
    pub marker: String,
    pub citation_id: String,
    pub keys: Vec<String>,
    pub display_text: String,
}

/// Summary returned by `upgrade_temp_citations` / `upgrade_temp_citations_in_parts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpgradeTempReport {
    pub markers_upgraded: usize,
    pub upgraded: Vec<UpgradedTempCitation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Upgrades `{Author, Year}`, `{Author, Year #RecNum}`, and `[@citekey]` temporary markers
/// in a single OOXML part into live `ADDIN ZOTERO_ITEM CSL_CITATION` fields via `PatchSet`.
pub fn upgrade_temp_citations(
    doc_xml: &str,
    library: &[BibEntry],
    superscript: bool,
) -> Result<(String, UpgradeTempReport), CiteError> {
    let (mut parts, mut rep) =
        upgrade_temp_citations_in_parts(&[("word/document.xml", doc_xml)], library, superscript)?;
    for u in &mut rep.upgraded {
        u.part = None;
    }
    let updated = parts
        .pop()
        .map(|(_, xml)| xml)
        .unwrap_or_else(|| doc_xml.to_string());
    Ok((updated, rep))
}

/// Upgrades temporary citation markers across multiple OOXML parts (`word/document.xml`,
/// `word/footnotes.xml`, `word/endnotes.xml`). Returns modified `(part_name, updated_xml)` pairs.
pub fn upgrade_temp_citations_in_parts(
    parts: &[(&str, &str)],
    library: &[BibEntry],
    superscript: bool,
) -> Result<(Vec<(String, String)>, UpgradeTempReport), CiteError> {
    let mut updated_parts = Vec::new();
    let mut upgraded = Vec::new();
    let mut warnings = Vec::new();
    let mut num_by_uri: HashMap<String, usize> = HashMap::new();
    let mut next_num = 1usize;

    for &(part_name, xml) in parts {
        let index = DocumentIndex::parse(xml)?;
        let note_spans = collect_note_spans(part_name, xml);
        let mut patches = PatchSet::new();
        let mut next_rev_id = index.revision_stats.max_id + 1;
        let mut split_ins_ids: HashSet<String> = HashSet::new();

        for para in &index.paragraphs {
            let note_index = if part_name == "word/document.xml" {
                0
            } else {
                note_spans
                    .iter()
                    .find(|(_, s, e)| para.span.start >= *s && para.span.end <= *e)
                    .map(|(id, _, _)| *id)
                    .unwrap_or(1)
            };

            let clusters = extract_editable_clusters_with_context(
                xml,
                para.span,
                false,
                index.incoming_complex_fields(para.span.start),
            )?;
            let para_tpl = extract_para_style_template(para.span.slice(xml));

            for cluster in &clusters {
                let raw_matches = scan_temp_markers(&cluster.combined_text);
                if raw_matches.is_empty() {
                    continue;
                }

                let mut resolved_matches: Vec<ResolvedMatch> = Vec::new();
                for m in raw_matches {
                    let marker_str = &cluster.combined_text[m.start..m.end];
                    match resolve_marker(&m.parsed_items, library, marker_str) {
                        Ok(items) => {
                            let cid = generate_citation_id();
                            let keys: Vec<String> =
                                items.iter().map(|i| i.entry.key.clone()).collect();
                            let display_text = if !superscript {
                                let json_items: Vec<Value> = items
                                    .iter()
                                    .enumerate()
                                    .map(|(idx, it)| resolved_item_to_citation_item(it, idx + 1))
                                    .collect();
                                format_author_year_items(&json_items)
                            } else {
                                let mut nums = Vec::with_capacity(items.len());
                                for it in &items {
                                    let n = *num_by_uri.entry(it.entry.uri.clone()).or_insert_with(
                                        || {
                                            let v = next_num;
                                            next_num += 1;
                                            v
                                        },
                                    );
                                    nums.push(n.to_string());
                                }
                                nums.join(",")
                            };
                            let field_xml =
                                ZoteroLiveBuilder::build_field_xml_with_specs_and_note_index(
                                    &cid,
                                    &items,
                                    &display_text,
                                    superscript,
                                    &para_tpl.run_style,
                                    note_index,
                                )?;
                            let wrapped_field = wrap_field_with_ins_split(
                                field_xml,
                                cluster.ins_wrapper.as_ref(),
                                &mut next_rev_id,
                                &mut split_ins_ids,
                            );
                            upgraded.push(UpgradedTempCitation {
                                part: Some(part_name.to_string()),
                                para_idx: para.index,
                                marker: marker_str.to_string(),
                                citation_id: cid,
                                keys,
                                display_text,
                            });
                            resolved_matches.push(ResolvedMatch {
                                start: m.start,
                                end: m.end,
                                field_xml: wrapped_field,
                            });
                        }
                        Err(msg) => {
                            warnings.push(format!("{part_name} p{}: {msg}", para.index));
                        }
                    }
                }

                if !resolved_matches.is_empty() {
                    apply_matches_to_cluster(cluster, &resolved_matches, &mut patches);
                }
            }
        }

        if !patches.is_empty() {
            let mut new_xml = patches.apply(xml)?;
            if !split_ins_ids.is_empty() {
                new_xml = collapse_empty_ins_for_ids(&new_xml, &split_ins_ids)?;
            }
            updated_parts.push((part_name.to_string(), new_xml));
        }
    }

    Ok((
        updated_parts,
        UpgradeTempReport {
            markers_upgraded: upgraded.len(),
            upgraded,
            warnings,
        },
    ))
}

struct ResolvedMatch {
    start: usize,
    end: usize,
    field_xml: String,
}

fn apply_matches_to_cluster(
    cluster: &EditableCluster,
    matches: &[ResolvedMatch],
    patches: &mut PatchSet,
) {
    let mut run_start = 0usize;
    for run in &cluster.runs {
        let run_end = run_start + run.text.len();
        let overlapping: Vec<&ResolvedMatch> = matches
            .iter()
            .filter(|m| m.start < run_end && m.end > run_start)
            .collect();
        if overlapping.is_empty() {
            run_start = run_end;
            continue;
        }

        // Completely swallowed interior runs are deleted cleanly.
        if overlapping
            .iter()
            .any(|m| m.start <= run_start && m.end >= run_end)
            && !overlapping.iter().any(|m| m.start == run_start)
        {
            patches.delete(run.run_span);
            run_start = run_end;
            continue;
        }

        let rpr = run.rpr_xml.as_deref().unwrap_or("");
        let mut rebuilt = String::new();
        let mut cursor = run_start;
        for m in overlapping {
            if m.start > cursor {
                let slice = &run.text[(cursor - run_start)..(m.start - run_start)];
                if !slice.is_empty() {
                    rebuilt.push_str(&format!(
                        "<w:r>{rpr}<w:t{}>{}</w:t></w:r>",
                        space_preserve_attr(slice),
                        escape_xml_text(slice)
                    ));
                }
            }
            if m.start >= run_start && m.start < run_end {
                rebuilt.push_str(&m.field_xml);
            }
            cursor = cursor.max(m.end.min(run_end));
        }
        if cursor < run_end {
            let tail = &run.text[(cursor - run_start)..];
            if !tail.is_empty() {
                rebuilt.push_str(&format!(
                    "<w:r>{rpr}<w:t{}>{}</w:t></w:r>",
                    space_preserve_attr(tail),
                    escape_xml_text(tail)
                ));
            }
        }

        if rebuilt.is_empty() {
            patches.delete(run.run_span);
        } else {
            patches.replace(run.run_span, rebuilt);
        }
        run_start = run_end;
    }
}

enum MarkerQuery {
    CiteKey {
        key: String,
        spec: CitationItemSpec,
    },
    AuthorYear {
        author_hint: String,
        year: Option<String>,
        rec_num: Option<String>,
        spec: CitationItemSpec,
    },
}

struct ScannedMarker {
    start: usize,
    end: usize,
    parsed_items: Vec<MarkerQuery>,
}

fn scan_temp_markers(text: &str) -> Vec<ScannedMarker> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'{' {
            // Skip {{mustache}} template variables completely.
            if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                if let Some(close) = text[i + 2..].find("}}") {
                    i += 2 + close + 2;
                    continue;
                }
            }
            if let Some(rel_close) = find_closing_single_brace(&text[i + 1..]) {
                let inner = &text[i + 1..i + 1 + rel_close];
                if let Some(parsed_items) = parse_curly_marker(inner) {
                    out.push(ScannedMarker {
                        start: i,
                        end: i + 1 + rel_close + 1,
                        parsed_items,
                    });
                    i = i + 1 + rel_close + 1;
                    continue;
                }
            }
        } else if bytes[i] == b'[' {
            if let Some(rel_close) = text[i + 1..].find(']') {
                let inner = &text[i + 1..i + 1 + rel_close];
                if !inner.contains('[') && !inner.contains('\n') {
                    if let Some(parsed_items) = parse_bracket_citekeys(inner) {
                        out.push(ScannedMarker {
                            start: i,
                            end: i + 1 + rel_close + 1,
                            parsed_items,
                        });
                        i = i + 1 + rel_close + 1;
                        continue;
                    }
                }
            }
        }
        i += text[i..].chars().next().map_or(1, char::len_utf8);
    }

    out
}

fn find_closing_single_brace(after_open: &str) -> Option<usize> {
    let bytes = after_open.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'{' || b == b'\n' || b == b'\r' {
            return None;
        }
        if b == b'}' {
            if idx + 1 < bytes.len() && bytes[idx + 1] == b'}' {
                return None;
            }
            return Some(idx);
        }
    }
    None
}

fn parse_bracket_citekeys(inner: &str) -> Option<Vec<MarkerQuery>> {
    let trimmed = inner.trim();
    if !trimmed.contains('@') {
        return None;
    }

    // Split by ';' first, or by ',' if all comma segments begin with '@'.
    let raw_segments: Vec<&str> = if trimmed.contains(';') {
        trimmed.split(';').collect()
    } else if trimmed
        .split(',')
        .filter(|s| !s.trim().is_empty())
        .all(|s| s.trim_start().starts_with('@'))
    {
        trimmed.split(',').collect()
    } else {
        vec![trimmed]
    };

    let mut parsed = Vec::with_capacity(raw_segments.len());
    for seg in raw_segments {
        let seg_t = seg.trim();
        if seg_t.is_empty() {
            continue;
        }
        // Locate standalone '@' (start of segment or preceded by whitespace).
        let at_pos = find_cite_at_offset(seg_t)?;
        let prefix = seg_t[..at_pos].trim();
        let after_at = &seg_t[at_pos + 1..];
        let key_len = after_at
            .bytes()
            .take_while(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':' | b'.'))
            .count();
        let key = after_at[..key_len].trim_end_matches('.');
        if key.is_empty() {
            return None;
        }
        let rest = after_at[key.len()..].trim();
        let (locator, label, suffix) = parse_bracket_locator_and_suffix(rest);

        parsed.push(MarkerQuery::CiteKey {
            key: key.to_string(),
            spec: CitationItemSpec {
                key: key.to_string(),
                locator,
                label,
                prefix: if prefix.is_empty() {
                    None
                } else {
                    Some(format!("{prefix} "))
                },
                suffix,
                suppress_author: false,
            },
        });
    }

    if parsed.is_empty() {
        None
    } else {
        Some(parsed)
    }
}

fn find_cite_at_offset(seg: &str) -> Option<usize> {
    for (idx, _) in seg.match_indices('@') {
        if idx == 0 || seg[..idx].ends_with(char::is_whitespace) {
            return Some(idx);
        }
    }
    None
}

fn parse_bracket_locator_and_suffix(
    rest: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    let trimmed = rest.trim().trim_start_matches(',').trim();
    if trimmed.is_empty() {
        return (None, None, None);
    }
    for (pfx, lbl) in [
        ("pp.", "page"),
        ("p.", "page"),
        ("chap.", "chapter"),
        ("sec.", "section"),
        ("Fig.", "figure"),
        ("Table", "table"),
        ("vol.", "volume"),
        ("para.", "paragraph"),
    ] {
        if let Some(after) = trimmed.strip_prefix(pfx) {
            let after_t = after.trim();
            if let Some((loc, tail)) = split_locator_value(after_t) {
                return (
                    Some(loc),
                    Some(lbl.to_string()),
                    if tail.is_empty() {
                        None
                    } else {
                        Some(tail.to_string())
                    },
                );
            }
        }
    }
    (None, None, Some(trimmed.to_string()))
}

fn split_locator_value(s: &str) -> Option<(String, &str)> {
    let mut end = 0usize;
    for ch in s.chars() {
        if ch.is_alphanumeric() || matches!(ch, '-' | '\u{2013}' | '.') {
            end += ch.len_utf8();
        } else {
            break;
        }
    }
    if end == 0 {
        return None;
    }
    let loc = s[..end].trim_end_matches('.').to_string();
    let tail = s[end..].trim();
    Some((loc, tail))
}

fn parse_curly_marker(inner: &str) -> Option<Vec<MarkerQuery>> {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for seg in trimmed.split(';') {
        let seg_t = seg.trim();
        if seg_t.is_empty() {
            continue;
        }
        let (prefix, main) = if let Some((pfx, body)) = seg_t.split_once('\\') {
            let p = pfx.trim();
            (
                if p.is_empty() {
                    None
                } else {
                    Some(format!("{p} "))
                },
                body.trim(),
            )
        } else {
            (None, seg_t)
        };

        // Parse optional #<rec_num>[@<pages>][ <suffix>]
        let (head, rec_num, pages, suffix) = if let Some(hash_idx) = main.find('#') {
            let head_part = main[..hash_idx].trim();
            let after_hash = &main[hash_idx + 1..];
            let rec_len = after_hash
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
                .count();
            if rec_len == 0 {
                return None;
            }
            let rec = after_hash[..rec_len].to_string();
            let after_rec = after_hash[rec_len..].trim_start();
            let (pg, sfx) = if let Some(after_at) = after_rec.strip_prefix('@') {
                let pg_len = after_at
                    .bytes()
                    .take_while(|b| !b.is_ascii_whitespace() && *b != b',')
                    .count();
                let p = after_at[..pg_len].trim().to_string();
                let tail = after_at[pg_len..].trim();
                (
                    if p.is_empty() { None } else { Some(p) },
                    if tail.is_empty() {
                        None
                    } else {
                        Some(tail.to_string())
                    },
                )
            } else if !after_rec.is_empty() {
                (None, Some(after_rec.to_string()))
            } else {
                (None, None)
            };
            (head_part, Some(rec), pg, sfx)
        } else {
            (main, None, None, None)
        };

        let (author_hint, year, suppress_author) = extract_author_and_year_from_head(head);
        if rec_num.is_none() && year.is_none() {
            return None;
        }
        if rec_num.is_none() && author_hint.is_empty() {
            return None;
        }

        out.push(MarkerQuery::AuthorYear {
            author_hint,
            year,
            rec_num,
            spec: CitationItemSpec {
                key: String::new(),
                locator: pages,
                label: None,
                prefix,
                suffix,
                suppress_author,
            },
        });
    }

    if out.is_empty() { None } else { Some(out) }
}

fn extract_author_and_year_from_head(head: &str) -> (String, Option<String>, bool) {
    let trimmed = head.trim();
    if let Some(after_comma) = trimmed.strip_prefix(',') {
        let yr = crate::endnote::extract_4digit_year(after_comma);
        return (String::new(), yr, true);
    }
    if let Some(comma_idx) = trimmed.rfind(',') {
        let auth = trimmed[..comma_idx].trim();
        let after = trimmed[comma_idx + 1..].trim();
        let yr = crate::endnote::extract_4digit_year(after);
        return (auth.to_string(), yr, false);
    }
    let yr = crate::endnote::extract_4digit_year(trimmed);
    let auth = match yr {
        Some(ref y) => trimmed.replace(y, "").trim().to_string(),
        None => trimmed.to_string(),
    };
    (auth, yr, false)
}

fn resolve_marker(
    queries: &[MarkerQuery],
    library: &[BibEntry],
    marker_raw: &str,
) -> Result<Vec<ResolvedCitationItem>, String> {
    let mut resolved = Vec::with_capacity(queries.len());
    for q in queries {
        match q {
            MarkerQuery::CiteKey { key, spec } => {
                let found = library
                    .iter()
                    .find(|e| {
                        e.key == *key
                            || e.uri == *key
                            || e.csl_json
                                .get("citation-key")
                                .and_then(|v| v.as_str())
                                .is_some_and(|ck| ck == key)
                    })
                    .cloned()
                    .ok_or_else(|| format!("unmatched citekey '@{key}' in {marker_raw}"))?;
                let mut final_spec = spec.clone();
                final_spec.key = found.key.clone();
                resolved.push(ResolvedCitationItem {
                    entry: found,
                    spec: final_spec,
                });
            }
            MarkerQuery::AuthorYear {
                author_hint,
                year,
                rec_num,
                spec,
            } => {
                let mut candidates: Vec<&BibEntry> = library.iter().collect();
                if let Some(rn) = rec_num {
                    let by_rec: Vec<&BibEntry> = candidates
                        .iter()
                        .copied()
                        .filter(|e| {
                            e.key == *rn
                                || e.uri.ends_with(&format!(":{rn}"))
                                || e.csl_json.get("_record_number").and_then(|v| match v {
                                    Value::String(s) => Some(s.trim() == rn),
                                    Value::Number(n) => Some(n.to_string() == *rn),
                                    _ => None,
                                }) == Some(true)
                        })
                        .collect();
                    if !by_rec.is_empty() {
                        candidates = by_rec;
                    }
                }
                if let Some(yr) = year {
                    let by_yr: Vec<&BibEntry> = candidates
                        .iter()
                        .copied()
                        .filter(|e| e.year.trim() == yr)
                        .collect();
                    candidates = by_yr;
                }
                if !author_hint.is_empty() {
                    let clean_hint = author_hint
                        .trim()
                        .trim_end_matches("et al.")
                        .trim_end_matches('等')
                        .trim();
                    let first_tok = clean_hint
                        .split(|c: char| c == '&' || c == ',' || c.is_whitespace())
                        .find(|s| !s.is_empty())
                        .unwrap_or(clean_hint)
                        .to_ascii_lowercase();
                    let by_auth: Vec<&BibEntry> = candidates
                        .iter()
                        .copied()
                        .filter(|e| {
                            let fa = e.first_author.trim().to_ascii_lowercase();
                            fa == first_tok || e.first_author.trim() == clean_hint
                        })
                        .collect();
                    candidates = by_auth;
                }

                match candidates.len() {
                    0 => return Err(format!("unmatched temporary marker {marker_raw}")),
                    1 => {
                        let entry = candidates[0].clone();
                        let mut final_spec = spec.clone();
                        final_spec.key = entry.key.clone();
                        if final_spec.locator.is_some() && final_spec.label.is_none() {
                            final_spec.label = Some("page".to_string());
                        }
                        resolved.push(ResolvedCitationItem {
                            entry,
                            spec: final_spec,
                        });
                    }
                    n => {
                        return Err(format!(
                            "ambiguous temporary marker {marker_raw} matched {n} entries"
                        ));
                    }
                }
            }
        }
    }
    Ok(resolved)
}

fn extract_ins_rev_id(open_tag: &str) -> Option<String> {
    let wrapped = format!("{open_tag}</w:ins>");
    let mut reader = Reader::from_str(&wrapped);
    if let Ok(Event::Start(ref e)) = reader.read_event() {
        for attr in e.attributes().flatten() {
            if matches!(attr.key.as_ref(), "w:id" | "id") {
                let val = attr
                    .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| attr.value.to_string());
                return Some(val);
            }
        }
    }
    None
}

fn rewrite_ins_open_tag_id(open_tag: &str, new_id: u64) -> String {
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

fn wrap_field_with_ins_split(
    field_xml: String,
    ins_wrapper: Option<&InsWrapperInfo>,
    next_rev_id: &mut u64,
    split_ins_ids: &mut HashSet<String>,
) -> String {
    let Some(ins) = ins_wrapper else {
        return field_xml;
    };
    if let Some(orig_id) = extract_ins_rev_id(&ins.open_tag) {
        split_ins_ids.insert(orig_id);
    }
    let new_id = *next_rev_id;
    *next_rev_id += 1;
    split_ins_ids.insert(new_id.to_string());
    let reopened = rewrite_ins_open_tag_id(&ins.open_tag, new_id);
    format!("</w:ins>{field_xml}{reopened}")
}

fn collapse_empty_ins_for_ids(
    xml: &str,
    target_ids: &HashSet<String>,
) -> Result<String, CiteError> {
    if target_ids.is_empty() || !xml.contains("<w:ins") {
        return Ok(xml.to_string());
    }
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut rpr_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut stack: Vec<(usize, bool, bool)> = Vec::new();
    let mut empty_candidates: Vec<ByteSpan> = Vec::new();

    let extract_id = |e: &quick_xml::events::BytesStart<'_>| -> Option<String> {
        for attr in e.attributes().flatten() {
            if matches!(attr.key.as_ref(), "w:id" | "id") {
                return Some(
                    attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| attr.value.to_string()),
                );
            }
        }
        None
    };

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(e) => e,
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Start(ref e) => match e.name().as_ref() {
                "w:rPr" => {
                    rpr_depth += 1;
                    if let Some(top) = stack.last_mut() {
                        top.2 = true;
                    }
                }
                "w:pPr" => {
                    ppr_depth += 1;
                    if let Some(top) = stack.last_mut() {
                        top.2 = true;
                    }
                }
                "w:ins" => {
                    let is_target = rpr_depth == 0
                        && ppr_depth == 0
                        && extract_id(e).is_some_and(|id| target_ids.contains(&id));
                    if !is_target && let Some(top) = stack.last_mut() {
                        top.2 = true;
                    }
                    stack.push((ev_start, is_target, false));
                }
                _ => {
                    if let Some(top) = stack.last_mut() {
                        top.2 = true;
                    }
                }
            },
            Event::Empty(ref e) => match e.name().as_ref() {
                "w:ins" if rpr_depth == 0 && ppr_depth == 0 => {
                    if extract_id(e).is_some_and(|id| target_ids.contains(&id)) {
                        empty_candidates.push(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    } else if let Some(top) = stack.last_mut() {
                        top.2 = true;
                    }
                }
                _ => {
                    if let Some(top) = stack.last_mut() {
                        top.2 = true;
                    }
                }
            },
            Event::End(ref e) => match e.name().as_ref() {
                "w:rPr" => rpr_depth = rpr_depth.saturating_sub(1),
                "w:pPr" => ppr_depth = ppr_depth.saturating_sub(1),
                "w:ins" => {
                    if let Some((start, is_target, has_content)) = stack.pop() {
                        if has_content {
                            if let Some(parent) = stack.last_mut() {
                                parent.2 = true;
                            }
                        } else if is_target {
                            empty_candidates.push(ByteSpan { start, end: ev_end });
                        }
                    }
                }
                _ => {}
            },
            Event::Text(ref e) => {
                if let Some(top) = stack.last_mut()
                    && !e.xml10_content().trim().is_empty()
                {
                    top.2 = true;
                }
            }
            _ => {}
        }
    }

    if empty_candidates.is_empty() {
        return Ok(xml.to_string());
    }

    empty_candidates.sort_by_key(|sp| (sp.start, std::cmp::Reverse(sp.end)));
    let mut patches = PatchSet::new();
    let mut last_deleted_end = 0usize;
    for sp in empty_candidates {
        if sp.start < last_deleted_end {
            continue;
        }
        patches.delete(sp);
        last_deleted_end = sp.end;
    }

    if patches.is_empty() {
        Ok(xml.to_string())
    } else {
        Ok(patches.apply(xml)?)
    }
}

fn collect_note_spans(part_name: &str, xml: &str) -> Vec<(u64, usize, usize)> {
    let target_tag = if part_name == "word/footnotes.xml" {
        "w:footnote"
    } else if part_name == "word/endnotes.xml" {
        "w:endnote"
    } else {
        return Vec::new();
    };
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut spans = Vec::new();
    let mut active: Option<(Option<u64>, usize)> = None;

    let parse_note_id = |e: &quick_xml::events::BytesStart<'_>| -> Option<u64> {
        for attr in e.attributes().flatten() {
            if attr.key.as_ref() == "w:id" {
                let val = attr
                    .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| attr.value.to_string());
                return val.trim().parse::<u64>().ok();
            }
        }
        None
    };

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(e) => e,
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Start(ref e) if e.name().as_ref() == target_tag && active.is_none() => {
                active = Some((parse_note_id(e), ev_start));
            }
            Event::Empty(ref e) if e.name().as_ref() == target_tag && active.is_none() => {
                if let Some(nid) = parse_note_id(e) {
                    spans.push((nid, ev_start, ev_end));
                }
            }
            Event::End(ref e) if e.name().as_ref() == target_tag => {
                if let Some((id_opt, start)) = active.take()
                    && let Some(nid) = id_opt
                {
                    spans.push((nid, start, ev_end));
                }
            }
            _ => {}
        }
    }
    spans
}

/// Confidence tier emitted by [`relink_plain_citations`] for each scanned plain-text marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelinkConfidence {
    High,
    Medium,
    Ambiguous,
    Unmatched,
}

/// Single plain-text citation marker evaluated by [`relink_plain_citations`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelinkMatchItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    pub para_idx: usize,
    pub marker: String,
    pub confidence: RelinkConfidence,
    pub score: f32,
    pub reason: String,
    pub applied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidate_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_text: Option<String>,
}

/// Summary report produced by [`relink_plain_citations`] and [`relink_plain_citations_in_parts`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RelinkPlainReport {
    pub dry_run: bool,
    pub markers_scanned: usize,
    pub markers_relinked: usize,
    pub high_confidence: usize,
    pub medium_confidence: usize,
    pub ambiguous: usize,
    pub unmatched: usize,
    pub references_parsed: usize,
    pub items: Vec<RelinkMatchItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Conservatively matches unlinked plain-text citation markers in `doc_xml` against
/// `entries` (from Zotero SQLite or `.bib`/`.ris`/`.json`) and an optional in-document
/// `References` / `Bibliography` numbered list.
///
/// Supports `(Author et al., Year)`, `(Author & Author, Year)`, `(Author, Year)`, and
/// numeric `[1]` / `[1,2]` / superscript numbers (when backed by an in-document numbered
/// reference list). Existing `ADDIN ZOTERO_ITEM` / `ADDIN EN.CITE` fields are preserved
/// untouched. When `dry_run` is `true`, computes and returns the staged XML preview
/// (for `--dry-run --diff` inspection) while marking `report.dry_run = true`,
/// `markers_relinked = 0`, and `applied = false`.
pub fn relink_plain_citations(
    doc_xml: &str,
    entries: &[BibEntry],
    dry_run: bool,
) -> Result<(String, RelinkPlainReport), CiteError> {
    let (mut parts, mut rep) =
        relink_plain_citations_in_parts(&[("word/document.xml", doc_xml)], entries, dry_run)?;
    for it in &mut rep.items {
        it.part = None;
    }
    let updated = parts
        .pop()
        .map(|(_, xml)| xml)
        .unwrap_or_else(|| doc_xml.to_string());
    Ok((updated, rep))
}

/// Multi-part variant of [`relink_plain_citations`] scanning `word/document.xml`,
/// `word/footnotes.xml`, and `word/endnotes.xml` while sharing the main document's
/// parsed `References` / `Bibliography` numbered list.
pub fn relink_plain_citations_in_parts(
    parts: &[(&str, &str)],
    entries: &[BibEntry],
    dry_run: bool,
) -> Result<(Vec<(String, String)>, RelinkPlainReport), CiteError> {
    // Parse numbered References / Bibliography from the main document part (if present).
    let doc_xml_opt = parts
        .iter()
        .find(|(name, _)| *name == "word/document.xml")
        .map(|(_, xml)| *xml)
        .or_else(|| parts.first().map(|(_, xml)| *xml));

    let (ref_map, ref_para_indices, references_parsed) = if let Some(main_xml) = doc_xml_opt {
        let main_index = DocumentIndex::parse(main_xml)?;
        parse_document_references(main_xml, &main_index, entries)?
    } else {
        (HashMap::new(), HashSet::new(), 0)
    };

    let mut report = RelinkPlainReport {
        dry_run,
        references_parsed,
        ..Default::default()
    };
    let mut updated_parts = Vec::new();

    for &(part_name, xml) in parts {
        let index = DocumentIndex::parse(xml)?;
        let note_spans = collect_note_spans(part_name, xml);
        let mut patches = PatchSet::new();
        let mut next_rev_id = index.revision_stats.max_id + 1;
        let mut split_ins_ids: HashSet<String> = HashSet::new();

        for para in &index.paragraphs {
            if part_name == "word/document.xml" && ref_para_indices.contains(&para.index) {
                continue;
            }
            let note_index = if part_name == "word/document.xml" {
                0
            } else {
                note_spans
                    .iter()
                    .find(|(_, s, e)| para.span.start >= *s && para.span.end <= *e)
                    .map(|(id, _, _)| *id)
                    .unwrap_or(1)
            };

            let clusters = extract_editable_clusters_with_context(
                xml,
                para.span,
                false,
                index.incoming_complex_fields(para.span.start),
            )?;
            let para_tpl = extract_para_style_template(para.span.slice(xml));

            for cluster in &clusters {
                let candidates = scan_plain_citation_candidates(cluster);
                if candidates.is_empty() {
                    continue;
                }

                let mut resolved_matches: Vec<ResolvedMatch> = Vec::new();
                for cand in candidates {
                    report.markers_scanned += 1;
                    let marker_str = &cluster.combined_text[cand.start..cand.end];
                    let outcome = resolve_plain_candidate(&cand, marker_str, entries, &ref_map);

                    match outcome {
                        PlainResolution::Matched {
                            items,
                            confidence,
                            score,
                            reason,
                        } => {
                            match confidence {
                                RelinkConfidence::High => report.high_confidence += 1,
                                RelinkConfidence::Medium => report.medium_confidence += 1,
                                _ => {}
                            }
                            let keys: Vec<String> =
                                items.iter().map(|i| i.entry.key.clone()).collect();
                            let display_text = cand.display_text.clone();
                            let cid = generate_citation_id();
                            let field_xml =
                                ZoteroLiveBuilder::build_field_xml_with_specs_and_note_index(
                                    &cid,
                                    &items,
                                    &display_text,
                                    cand.superscript,
                                    &para_tpl.run_style,
                                    note_index,
                                )?;
                            let wrapped_field = wrap_field_with_ins_split(
                                field_xml,
                                cluster.ins_wrapper.as_ref(),
                                &mut next_rev_id,
                                &mut split_ins_ids,
                            );
                            if !dry_run {
                                report.markers_relinked += 1;
                            }
                            report.items.push(RelinkMatchItem {
                                part: Some(part_name.to_string()),
                                para_idx: para.index,
                                marker: marker_str.to_string(),
                                confidence,
                                score,
                                reason,
                                applied: !dry_run,
                                citation_id: if dry_run { None } else { Some(cid) },
                                keys,
                                candidate_keys: Vec::new(),
                                display_text: Some(display_text),
                            });
                            resolved_matches.push(ResolvedMatch {
                                start: cand.start,
                                end: cand.end,
                                field_xml: wrapped_field,
                            });
                        }
                        PlainResolution::Ambiguous {
                            candidate_keys,
                            reason,
                        } => {
                            report.ambiguous += 1;
                            report.warnings.push(format!(
                                "{part_name} p{}: {marker_str}: {reason}",
                                para.index
                            ));
                            report.items.push(RelinkMatchItem {
                                part: Some(part_name.to_string()),
                                para_idx: para.index,
                                marker: marker_str.to_string(),
                                confidence: RelinkConfidence::Ambiguous,
                                score: 0.0,
                                reason,
                                applied: false,
                                citation_id: None,
                                keys: Vec::new(),
                                candidate_keys,
                                display_text: None,
                            });
                        }
                        PlainResolution::Unmatched { reason } => {
                            report.unmatched += 1;
                            report.warnings.push(format!(
                                "{part_name} p{}: {marker_str}: {reason}",
                                para.index
                            ));
                            report.items.push(RelinkMatchItem {
                                part: Some(part_name.to_string()),
                                para_idx: para.index,
                                marker: marker_str.to_string(),
                                confidence: RelinkConfidence::Unmatched,
                                score: 0.0,
                                reason,
                                applied: false,
                                citation_id: None,
                                keys: Vec::new(),
                                candidate_keys: Vec::new(),
                                display_text: None,
                            });
                        }
                    }
                }

                if !resolved_matches.is_empty() {
                    apply_matches_to_cluster(cluster, &resolved_matches, &mut patches);
                }
            }
        }

        if !patches.is_empty() {
            let mut new_xml = patches.apply(xml)?;
            if !split_ins_ids.is_empty() {
                new_xml = collapse_empty_ins_for_ids(&new_xml, &split_ins_ids)?;
            }
            updated_parts.push((part_name.to_string(), new_xml));
        }
    }

    Ok((updated_parts, report))
}

#[derive(Clone)]
enum RefListResolution {
    Unique {
        entry: BibEntry,
        confidence: RelinkConfidence,
        score: f32,
        reason: String,
    },
    Ambiguous {
        candidate_keys: Vec<String>,
        reason: String,
    },
    Unmatched {
        reason: String,
    },
}

fn extract_para_text_and_meta(para_xml: &str) -> (String, bool, Option<String>) {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);
    let mut text = String::new();
    let mut has_num_pr = false;
    let mut p_style = None;
    let mut del_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut pr_change_depth = 0usize;
    let mut in_wt = false;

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
                "w:pPrChange" | "w:rPrChange" => pr_change_depth += 1,
                _ if pr_change_depth > 0 => {}
                "w:numPr" => has_num_pr = true,
                "w:t" | "w:delText" => in_wt = true,
                "w:pStyle" => {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "w:val" {
                            p_style = Some(attr.value.to_string());
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 || txbx_depth > 0 || del_depth > 0 || pr_change_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    "w:numPr" => has_num_pr = true,
                    "w:tab" | "w:br" | "w:cr" => text.push(' '),
                    "w:pStyle" => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "w:val" {
                                p_style = Some(attr.value.to_string());
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth = fallback_depth.saturating_sub(1),
                _ if fallback_depth > 0 => {}
                "w:txbxContent" => txbx_depth = txbx_depth.saturating_sub(1),
                _ if txbx_depth > 0 => {}
                "w:del" | "w:moveFrom" => del_depth = del_depth.saturating_sub(1),
                _ if del_depth > 0 => {}
                "w:pPrChange" | "w:rPrChange" => {
                    pr_change_depth = pr_change_depth.saturating_sub(1);
                }
                "w:t" | "w:delText" => in_wt = false,
                _ => {}
            },
            Ok(Event::Text(ref e))
                if in_wt
                    && fallback_depth == 0
                    && txbx_depth == 0
                    && del_depth == 0
                    && pr_change_depth == 0 =>
            {
                text.push_str(&e.xml10_content());
            }
            Ok(Event::CData(ref e))
                if in_wt
                    && fallback_depth == 0
                    && txbx_depth == 0
                    && del_depth == 0
                    && pr_change_depth == 0 =>
            {
                text.push_str(e.as_ref());
            }
            Ok(Event::GeneralRef(ref e))
                if in_wt
                    && fallback_depth == 0
                    && txbx_depth == 0
                    && del_depth == 0
                    && pr_change_depth == 0 =>
            {
                if let Ok(decoded) = wordx_span::decode_general_ref(e) {
                    text.push_str(&decoded);
                }
            }
            _ => {}
        }
    }

    (text, has_num_pr, p_style)
}

fn is_references_heading(plain: &str) -> bool {
    let trimmed = plain.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return false;
    }
    let stripped = trimmed
        .trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | ')' | ' '))
        .trim()
        .trim_end_matches(':')
        .trim_end_matches('：')
        .to_ascii_lowercase();
    matches!(
        stripped.as_str(),
        "references"
            | "bibliography"
            | "works cited"
            | "literature cited"
            | "reference list"
            | "参考文献"
    )
}

fn is_post_references_heading(plain: &str, p_style: Option<&str>) -> bool {
    let trimmed = plain.trim();
    if trimmed.is_empty() || trimmed.len() > 80 {
        return false;
    }
    let lower = trimmed
        .trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | ')' | ' '))
        .trim()
        .trim_end_matches(':')
        .to_ascii_lowercase();
    let is_known_tail = matches!(
        lower.as_str(),
        "appendix"
            | "appendices"
            | "acknowledgements"
            | "acknowledgments"
            | "supplementary information"
            | "supplementary material"
            | "supporting information"
            | "figure legends"
            | "figures"
            | "tables"
            | "author contributions"
            | "competing interests"
            | "data availability"
            | "code availability"
            | "funding"
            | "致谢"
            | "附录"
    );
    if is_known_tail {
        return true;
    }
    p_style.is_some_and(|st| {
        let sl = st.to_ascii_lowercase();
        sl.starts_with("heading") || sl.starts_with("标题")
    })
}

fn parse_numbered_reference_line(plain: &str) -> Option<(usize, &str)> {
    let trimmed = plain.trim();
    if let Some(after_open) = trimmed.strip_prefix('[') {
        let digits_len = after_open
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits_len > 0 && digits_len <= 4 && after_open[digits_len..].starts_with(']') {
            let n = after_open[..digits_len].parse::<usize>().ok()?;
            if (1..=999).contains(&n) {
                let body = after_open[digits_len + 1..].trim();
                if !body.is_empty() {
                    return Some((n, body));
                }
            }
        }
    }
    let digits_len = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len > 0 && digits_len <= 3 {
        let rest = &trimmed[digits_len..];
        if let Some(after_sep) = rest.strip_prefix('.').or_else(|| rest.strip_prefix(')')) {
            if after_sep.starts_with(char::is_whitespace) {
                let n = trimmed[..digits_len].parse::<usize>().ok()?;
                let body = after_sep.trim();
                if (1..=999).contains(&n) && !body.is_empty() {
                    return Some((n, body));
                }
            }
        }
    }
    None
}

fn parse_document_references(
    doc_xml: &str,
    index: &DocumentIndex,
    entries: &[BibEntry],
) -> Result<(HashMap<usize, RefListResolution>, HashSet<usize>, usize), CiteError> {
    let mut ref_map: HashMap<usize, RefListResolution> = HashMap::new();
    let mut ref_para_indices: HashSet<usize> = HashSet::new();
    let mut in_refs = false;
    let mut next_auto_num = 0usize;

    for para in &index.paragraphs {
        let p_xml = para.span.slice(doc_xml);
        let (plain, has_num_pr, p_style) = extract_para_text_and_meta(p_xml);
        let trimmed = plain.trim();

        if !in_refs {
            if is_references_heading(trimmed) {
                in_refs = true;
                ref_para_indices.insert(para.index);
            }
            continue;
        }

        if trimmed.is_empty() {
            continue;
        }

        if is_post_references_heading(trimmed, p_style.as_deref()) {
            in_refs = false;
            continue;
        }

        if let Some((num, body)) = parse_numbered_reference_line(trimmed) {
            ref_para_indices.insert(para.index);
            next_auto_num = num;
            ref_map.insert(num, match_reference_text(body, entries));
        } else if has_num_pr {
            ref_para_indices.insert(para.index);
            next_auto_num += 1;
            ref_map.insert(next_auto_num, match_reference_text(trimmed, entries));
        } else if trimmed.len() >= 15 && extract_4digit_year(trimmed).is_some() {
            // Continuation or unnumbered ref-like paragraph inside References section: protect from relinking.
            ref_para_indices.insert(para.index);
        }
    }

    let count = ref_map.len();
    Ok((ref_map, ref_para_indices, count))
}

fn extract_doi_from_text(text: &str) -> Option<String> {
    for tok in text.split_whitespace() {
        let cleaned = strip_doi_prefix(tok)
            .trim_matches(|c: char| matches!(c, '.' | ',' | ';' | ')' | ']' | '>'))
            .to_ascii_lowercase();
        if cleaned.starts_with("10.") && cleaned.contains('/') && cleaned.len() >= 8 {
            return Some(cleaned);
        }
    }
    None
}

fn normalize_alnum_words(s: &str) -> Vec<String> {
    let folded = fold_latin_accents(s);
    folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

fn match_reference_text(ref_body: &str, entries: &[BibEntry]) -> RefListResolution {
    if entries.is_empty() {
        return RefListResolution::Unmatched {
            reason: "reference library is empty".to_string(),
        };
    }

    // 1. Exact DOI match if present in reference line.
    if let Some(ref_doi) = extract_doi_from_text(ref_body) {
        let doi_hits: Vec<&BibEntry> = entries
            .iter()
            .filter(|e| {
                e.csl_json
                    .get("DOI")
                    .or_else(|| e.csl_json.get("doi"))
                    .and_then(|v| v.as_str())
                    .map(|d| strip_doi_prefix(d).to_ascii_lowercase())
                    .is_some_and(|d| d == ref_doi)
            })
            .collect();
        if doi_hits.len() == 1 {
            return RefListResolution::Unique {
                entry: doi_hits[0].clone(),
                confidence: RelinkConfidence::High,
                score: 0.99,
                reason: format!("matched reference entry via DOI {ref_doi}"),
            };
        } else if doi_hits.len() > 1 {
            return RefListResolution::Ambiguous {
                candidate_keys: doi_hits.iter().map(|e| e.key.clone()).collect(),
                reason: format!("DOI {ref_doi} matched {} library entries", doi_hits.len()),
            };
        }
    }

    let ref_norm_joined = normalize_alnum_words(ref_body).join(" ");
    let ref_words: HashSet<String> = normalize_alnum_words(ref_body).into_iter().collect();

    let mut title_hits: Vec<(&BibEntry, bool, bool)> = Vec::new();
    let mut author_year_hits: Vec<(&BibEntry, bool, usize)> = Vec::new();

    for entry in entries {
        let yr_ok = !entry.year.trim().is_empty() && ref_body.contains(entry.year.trim());
        let auth_ok = !entry.first_author.trim().is_empty()
            && entry.first_author != "Unknown"
            && author_surname_matches_text(&entry.first_author, ref_body);

        let title_words = normalize_alnum_words(&entry.title);
        let title_joined = title_words.join(" ");
        let exact_title_hit = title_words.len() >= 2
            && title_joined.len() >= 10
            && ref_norm_joined.contains(&title_joined);

        let sig_words: Vec<&String> = title_words.iter().filter(|w| w.len() >= 4).collect();
        let overlap_count = sig_words.iter().filter(|w| ref_words.contains(**w)).count();
        let strong_title_overlap = !sig_words.is_empty()
            && overlap_count * 10 >= sig_words.len() * 7
            && overlap_count >= 2;

        if exact_title_hit && (yr_ok || auth_ok || entry.year.trim().is_empty()) {
            title_hits.push((entry, auth_ok, yr_ok));
        } else if auth_ok && yr_ok {
            let journal_hit = entry
                .csl_json
                .get("container-title")
                .and_then(|v| v.as_str())
                .map(normalize_alnum_words)
                .filter(|jw| !jw.is_empty())
                .is_some_and(|jw| ref_norm_joined.contains(&jw.join(" ")));
            author_year_hits.push((entry, journal_hit || strong_title_overlap, overlap_count));
        }
    }

    if title_hits.len() == 1 {
        return RefListResolution::Unique {
            entry: title_hits[0].0.clone(),
            confidence: RelinkConfidence::High,
            score: 0.95,
            reason: "matched reference list entry by title and author/year".to_string(),
        };
    } else if title_hits.len() > 1 {
        let refined: Vec<&BibEntry> = title_hits
            .iter()
            .filter(|(_, a, y)| *a && *y)
            .map(|(e, _, _)| *e)
            .collect();
        if refined.len() == 1 {
            return RefListResolution::Unique {
                entry: refined[0].clone(),
                confidence: RelinkConfidence::High,
                score: 0.93,
                reason: "matched reference list entry by title, author, and year".to_string(),
            };
        }
        return RefListResolution::Ambiguous {
            candidate_keys: title_hits.iter().map(|(e, _, _)| e.key.clone()).collect(),
            reason: format!(
                "reference entry title matched {} library items",
                title_hits.len()
            ),
        };
    }

    if author_year_hits.len() == 1 {
        let (entry, extra_ok, _) = author_year_hits[0];
        let (conf, score, reason) = if extra_ok {
            (
                RelinkConfidence::High,
                0.88,
                "matched reference list entry by author, year, and journal/title overlap"
                    .to_string(),
            )
        } else {
            (
                RelinkConfidence::Medium,
                0.76,
                "matched reference list entry uniquely by first author and year".to_string(),
            )
        };
        return RefListResolution::Unique {
            entry: entry.clone(),
            confidence: conf,
            score,
            reason,
        };
    } else if author_year_hits.len() > 1 {
        let strong: Vec<&BibEntry> = author_year_hits
            .iter()
            .filter(|(_, extra, _)| *extra)
            .map(|(e, _, _)| *e)
            .collect();
        if strong.len() == 1 {
            return RefListResolution::Unique {
                entry: strong[0].clone(),
                confidence: RelinkConfidence::High,
                score: 0.86,
                reason: "disambiguated reference list entry via journal/title overlap".to_string(),
            };
        }
        return RefListResolution::Ambiguous {
            candidate_keys: author_year_hits
                .iter()
                .map(|(e, _, _)| e.key.clone())
                .collect(),
            reason: format!(
                "reference list entry matched {} library items on author + year",
                author_year_hits.len()
            ),
        };
    }

    RefListResolution::Unmatched {
        reason: "no library entry matched this numbered reference".to_string(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthorPatternKind {
    Single,
    TwoAuthors,
    EtAl,
}

struct AuthorYearSeg {
    author1: String,
    author2: Option<String>,
    year: String,
    kind: AuthorPatternKind,
    prefix: Option<String>,
    locator: Option<String>,
    label: Option<String>,
}

enum CandidateKind {
    AuthorYear(Vec<AuthorYearSeg>),
    Numeric(Vec<usize>),
}

struct PlainCandidate {
    start: usize,
    end: usize,
    display_text: String,
    superscript: bool,
    kind: CandidateKind,
}

fn scan_plain_citation_candidates(cluster: &EditableCluster) -> Vec<PlainCandidate> {
    let mut out = Vec::new();
    let mut covered_ranges: Vec<(usize, usize)> = Vec::new();

    // 1. Scan contiguous superscript numeric runs first (e.g. `1`, `1,2`, `1–3`, `[1]`).
    let mut run_offset = 0usize;
    let runs = &cluster.runs;
    let mut r_idx = 0usize;
    while r_idx < runs.len() {
        let r_start = run_offset;
        if is_superscript_rpr(runs[r_idx].rpr_xml.as_deref()) {
            let mut group_end = r_start + runs[r_idx].text.len();
            let mut group_text = runs[r_idx].text.clone();
            let mut j = r_idx + 1;
            while j < runs.len() && is_superscript_rpr(runs[j].rpr_xml.as_deref()) {
                group_end += runs[j].text.len();
                group_text.push_str(&runs[j].text);
                j += 1;
            }
            let trimmed = group_text.trim();
            let before_text = &cluster.combined_text[..r_start];
            if !trimmed.is_empty() && !looks_like_math_or_unit_superscript(before_text, trimmed) {
                let inner = trimmed
                    .strip_prefix('[')
                    .and_then(|s| s.strip_suffix(']'))
                    .unwrap_or(trimmed);
                if let Some(nums) = parse_numeric_list(inner) {
                    let lead_ws = group_text.len() - group_text.trim_start().len();
                    let trail_ws = group_text.len() - group_text.trim_end().len();
                    let s = r_start + lead_ws;
                    let e = group_end - trail_ws;
                    if s < e {
                        covered_ranges.push((s, e));
                        out.push(PlainCandidate {
                            start: s,
                            end: e,
                            display_text: trimmed.to_string(),
                            superscript: true,
                            kind: CandidateKind::Numeric(nums),
                        });
                    }
                }
            }
            run_offset = group_end;
            r_idx = j;
        } else {
            run_offset += runs[r_idx].text.len();
            r_idx += 1;
        }
    }

    // 2. Scan plain-text `(...)` author-year and `[...]` numeric markers in combined_text.
    let text = &cluster.combined_text;
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if covered_ranges.iter().any(|&(s, e)| i >= s && i < e) {
            i += text[i..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        if bytes[i] == b'(' {
            if let Some(rel_close) = find_simple_paren_close(&text[i + 1..]) {
                let end = i + 1 + rel_close + 1;
                if !covered_ranges.iter().any(|&(s, e)| i < e && end > s) {
                    let inner = &text[i + 1..end - 1];
                    if let Some(segs) = parse_parenthetical_author_year(inner) {
                        out.push(PlainCandidate {
                            start: i,
                            end,
                            display_text: text[i..end].to_string(),
                            superscript: false,
                            kind: CandidateKind::AuthorYear(segs),
                        });
                        i = end;
                        continue;
                    }
                }
            }
        } else if bytes[i] == b'[' {
            if let Some(rel_close) = text[i + 1..].find(']') {
                let end = i + 1 + rel_close + 1;
                let inner = &text[i + 1..end - 1];
                if !inner.contains('[')
                    && !inner.contains('\n')
                    && !covered_ranges.iter().any(|&(s, e)| i < e && end > s)
                {
                    if let Some(nums) = parse_numeric_list(inner) {
                        out.push(PlainCandidate {
                            start: i,
                            end,
                            display_text: text[i..end].to_string(),
                            superscript: false,
                            kind: CandidateKind::Numeric(nums),
                        });
                        i = end;
                        continue;
                    }
                }
            }
        }
        i += text[i..].chars().next().map_or(1, char::len_utf8);
    }

    out.sort_by_key(|c| c.start);
    out
}

fn is_superscript_rpr(rpr_xml: Option<&str>) -> bool {
    let Some(raw) = rpr_xml else {
        return false;
    };
    let mut reader = Reader::from_str(raw);
    let mut pr_change_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut is_sup = false;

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
                "w:vertAlign" => {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "w:val" {
                            is_sup = attr
                                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                .is_ok_and(|v| v.trim().eq_ignore_ascii_case("superscript"));
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(ref e))
                if fallback_depth == 0
                    && txbx_depth == 0
                    && del_depth == 0
                    && pr_change_depth == 0
                    && e.name().as_ref() == "w:vertAlign" =>
            {
                for attr in e.attributes().flatten() {
                    if attr.key.as_ref() == "w:val" {
                        is_sup = attr
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                            .is_ok_and(|v| v.trim().eq_ignore_ascii_case("superscript"));
                    }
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
                _ => {}
            },
            _ => {}
        }
    }
    is_sup
}

fn looks_like_math_or_unit_superscript(before: &str, sup_trimmed: &str) -> bool {
    if sup_trimmed.starts_with('-')
        || sup_trimmed.starts_with('\u{2212}')
        || sup_trimmed.starts_with('+')
    {
        return true;
    }
    let b = before.trim_end();
    if b.is_empty() {
        return true;
    }
    if b.ends_with("10")
        || b.ends_with('=')
        || b.ends_with('+')
        || b.ends_with('-')
        || b.ends_with('\u{2212}')
        || b.ends_with('^')
        || b.ends_with('*')
        || b.ends_with('/')
        || b.ends_with('(')
    {
        return true;
    }
    // Single-letter or unit abbreviations right before superscript (e.g. m^2, s^-1, km^2, x^2).
    if let Some(last_tok) = b
        .split(|c: char| c.is_whitespace() || matches!(c, '(' | '[' | ',' | ';'))
        .next_back()
    {
        if matches!(
            last_tok,
            "m" | "cm"
                | "mm"
                | "km"
                | "s"
                | "kg"
                | "g"
                | "yr"
                | "hPa"
                | "Pa"
                | "K"
                | "W"
                | "J"
                | "N"
                | "V"
                | "A"
                | "Hz"
                | "x"
                | "y"
                | "z"
                | "n"
                | "R"
                | "r"
        ) {
            return true;
        }
    }
    false
}

fn find_simple_paren_close(after_open: &str) -> Option<usize> {
    for (idx, ch) in after_open.char_indices() {
        if ch == '(' || ch == '\n' || ch == '\r' {
            return None;
        }
        if ch == ')' {
            return Some(idx);
        }
    }
    None
}

fn parse_numeric_list(raw: &str) -> Option<Vec<usize>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('@') {
        return None;
    }
    let mut nums = Vec::new();
    for part in trimmed.split(',') {
        let p = part.trim();
        if p.is_empty() {
            return None;
        }
        let range_sep = if p.contains('\u{2013}') {
            Some('\u{2013}')
        } else if p.contains('-') {
            Some('-')
        } else {
            None
        };
        if let Some(sep) = range_sep {
            let (a_str, b_str) = p.split_once(sep)?;
            let a = a_str.trim().parse::<usize>().ok()?;
            let b = b_str.trim().parse::<usize>().ok()?;
            if a == 0 || b < a || b - a > 20 || b > 999 {
                return None;
            }
            for n in a..=b {
                nums.push(n);
            }
        } else {
            let n = p.parse::<usize>().ok()?;
            if !(1..=999).contains(&n) {
                return None;
            }
            nums.push(n);
        }
    }
    if nums.is_empty() { None } else { Some(nums) }
}

fn parse_parenthetical_author_year(inner: &str) -> Option<Vec<AuthorYearSeg>> {
    let trimmed = inner.trim();
    if trimmed.is_empty() || trimmed.contains('=') || trimmed.contains('<') || trimmed.contains('>')
    {
        return None;
    }
    let mut out = Vec::new();
    for raw_seg in trimmed.split(';') {
        let seg = raw_seg.trim();
        if seg.is_empty() {
            continue;
        }
        out.push(parse_single_author_year_seg(seg)?);
    }
    if out.is_empty() { None } else { Some(out) }
}

fn parse_single_author_year_seg(seg: &str) -> Option<AuthorYearSeg> {
    let mut body = seg.trim();
    let mut prefix: Option<String> = None;
    for pfx in [
        "see also ",
        "see ",
        "cf. ",
        "e.g., ",
        "e.g. ",
        "for example, ",
    ] {
        if body.len() > pfx.len()
            && body
                .get(..pfx.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(pfx))
        {
            prefix = Some(body[..pfx.len()].to_string());
            body = body[pfx.len()..].trim();
            break;
        }
    }

    // Optional trailing locator after year, e.g. "Smith et al., 2020, p. 12".
    let (head_with_year, locator, label) = split_trailing_locator(body);

    // Must end with a 4-digit year in 1800..=2100.
    let h_trimmed = head_with_year.trim();
    if h_trimmed.len() < 6 {
        return None;
    }
    let bytes = h_trimmed.as_bytes();
    let tail_start = h_trimmed.len().checked_sub(4)?;
    if !bytes[tail_start..].iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year_slice = &h_trimmed[tail_start..];
    let y_num: u16 = year_slice.parse().ok()?;
    if !(1800..=2100).contains(&y_num) {
        return None;
    }
    // Ensure year is preceded by whitespace or comma (not e.g. `foo2020`).
    let before_year = &h_trimmed[..tail_start];
    if !before_year.ends_with(|c: char| c.is_whitespace() || c == ',') {
        return None;
    }
    let author_part = before_year
        .trim_end_matches(|c: char| c.is_whitespace() || c == ',')
        .trim();
    if author_part.is_empty() {
        return None;
    }

    let (author1, author2, kind) = if let Some(base) = strip_et_al_suffix(author_part) {
        (base.to_string(), None, AuthorPatternKind::EtAl)
    } else if let Some((a1, a2)) = split_two_authors(author_part) {
        (
            a1.to_string(),
            Some(a2.to_string()),
            AuthorPatternKind::TwoAuthors,
        )
    } else {
        (author_part.to_string(), None, AuthorPatternKind::Single)
    };

    if !is_plausible_author_token(&author1) {
        return None;
    }
    if let Some(ref a2) = author2 {
        if !is_plausible_author_token(a2) {
            return None;
        }
    }

    Some(AuthorYearSeg {
        author1,
        author2,
        year: year_slice.to_string(),
        kind,
        prefix,
        locator,
        label,
    })
}

fn split_trailing_locator(body: &str) -> (&str, Option<String>, Option<String>) {
    for marker in [", pp.", ", p.", ", chap.", ", sec.", ", Fig.", ", Table"] {
        if let Some(idx) = body.find(marker) {
            let head = &body[..idx];
            let rest = body[idx + 2..].trim();
            let (loc, lbl, _) = parse_bracket_locator_and_suffix(rest);
            if loc.is_some() {
                return (head, loc, lbl);
            }
        }
    }
    (body, None, None)
}

fn strip_et_al_suffix(s: &str) -> Option<&str> {
    let t = s.trim();
    for sfx in ["et al.", "et al", "等"] {
        let Some(split) = t.len().checked_sub(sfx.len()) else {
            continue;
        };
        if split > 0
            && t.get(split..)
                .is_some_and(|tail| tail.eq_ignore_ascii_case(sfx))
        {
            let head = t[..split].trim_end_matches(',').trim();
            if !head.is_empty() {
                return Some(head);
            }
        }
    }
    None
}

fn split_two_authors(s: &str) -> Option<(&str, &str)> {
    for sep in [" & ", " and ", "、"] {
        if let Some((a, b)) = s.split_once(sep) {
            let at = a.trim().trim_end_matches(',');
            let bt = b.trim();
            if !at.is_empty() && !bt.is_empty() && !bt.contains('&') {
                return Some((at, bt));
            }
        }
    }
    None
}

fn is_plausible_author_token(tok: &str) -> bool {
    let t = tok.trim();
    if t.is_empty() || t.len() > 64 {
        return false;
    }
    if t.chars()
        .any(|c| c.is_ascii_digit() || matches!(c, '=' | '<' | '>' | '/' | '*' | ':'))
    {
        return false;
    }
    let words: Vec<&str> = t.split_whitespace().collect();
    if words.is_empty() || words.len() > 5 {
        return false;
    }
    let first_lower = words[0].trim_end_matches('.').to_ascii_lowercase();
    if matches!(
        first_lower.as_str(),
        "fig"
            | "figure"
            | "table"
            | "eq"
            | "equation"
            | "section"
            | "sec"
            | "chapter"
            | "appendix"
            | "supplement"
            | "panel"
            | "model"
            | "run"
            | "case"
            | "step"
            | "scenario"
            | "phase"
            | "part"
            | "page"
            | "vol"
            | "in"
            | "on"
            | "at"
            | "by"
            | "for"
            | "from"
            | "since"
            | "until"
            | "before"
            | "after"
            | "during"
            | "between"
            | "around"
            | "circa"
            | "ca"
            | "early"
            | "late"
            | "mid"
            | "year"
            | "years"
            | "january"
            | "february"
            | "march"
            | "april"
            | "may"
            | "june"
            | "july"
            | "august"
            | "september"
            | "october"
            | "november"
            | "december"
            | "spring"
            | "summer"
            | "autumn"
            | "fall"
            | "winter"
    ) {
        return false;
    }
    // Must contain at least one uppercase ASCII letter or non-ASCII alphabetic char (e.g. CJK/accented).
    t.chars()
        .any(|c| c.is_ascii_uppercase() || (!c.is_ascii() && c.is_alphabetic()))
}

fn fold_latin_accents(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ('\u{0300}'..='\u{036F}').contains(&ch) {
            continue;
        }
        match ch {
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'ā' | 'ă' | 'ą' => out.push('a'),
            'Á' | 'À' | 'Â' | 'Ä' | 'Ã' | 'Å' | 'Ā' | 'Ă' | 'Ą' => out.push('A'),
            'é' | 'è' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => out.push('e'),
            'É' | 'È' | 'Ê' | 'Ë' | 'Ē' | 'Ė' | 'Ę' | 'Ě' => out.push('E'),
            'í' | 'ì' | 'î' | 'ï' | 'ī' | 'į' | 'ı' => out.push('i'),
            'Í' | 'Ì' | 'Î' | 'Ï' | 'Ī' | 'Į' | 'İ' => out.push('I'),
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' | 'ō' | 'ő' => out.push('o'),
            'Ó' | 'Ò' | 'Ô' | 'Ö' | 'Õ' | 'Ø' | 'Ō' | 'Ő' => out.push('O'),
            'ú' | 'ù' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' => out.push('u'),
            'Ú' | 'Ù' | 'Û' | 'Ü' | 'Ū' | 'Ů' | 'Ű' => out.push('U'),
            'ñ' | 'ń' | 'ň' => out.push('n'),
            'Ñ' | 'Ń' | 'Ň' => out.push('N'),
            'ç' | 'ć' | 'č' | 'ċ' => out.push('c'),
            'Ç' | 'Ć' | 'Č' | 'Ċ' => out.push('C'),
            'š' | 'ś' | 'ş' => out.push('s'),
            'Š' | 'Ś' | 'Ş' => out.push('S'),
            'ž' | 'ź' | 'ż' => out.push('z'),
            'Ž' | 'Ź' | 'Ż' => out.push('Z'),
            'ř' => out.push('r'),
            'Ř' => out.push('R'),
            'ł' => out.push('l'),
            'Ł' => out.push('L'),
            'ý' | 'ÿ' => out.push('y'),
            'Ý' | 'Ÿ' => out.push('Y'),
            'ß' => out.push_str("ss"),
            _ => out.push(ch),
        }
    }
    out
}

fn normalize_surname(s: &str) -> String {
    let t = s.trim();
    fold_latin_accents(t).to_lowercase()
}

fn author_surname_matches_text(surname: &str, text: &str) -> bool {
    let norm_sur = normalize_surname(surname);
    if norm_sur.is_empty() {
        return false;
    }
    let norm_text = fold_latin_accents(text).to_lowercase();
    for (idx, _) in norm_text.match_indices(&norm_sur) {
        let before_ok = idx == 0
            || !norm_text[..idx]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric());
        let after_idx = idx + norm_sur.len();
        let after_ok = after_idx == norm_text.len()
            || !norm_text[after_idx..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

fn entry_authors_surnames(entry: &BibEntry) -> Vec<String> {
    if let Some(arr) = entry.csl_json.get("author").and_then(|v| v.as_array()) {
        let list: Vec<String> = arr
            .iter()
            .filter_map(|p| {
                p.get("family")
                    .or_else(|| p.get("literal"))
                    .or_else(|| p.get("name"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .collect();
        if !list.is_empty() {
            return list;
        }
    }
    if !entry.first_author.trim().is_empty() && entry.first_author != "Unknown" {
        vec![entry.first_author.trim().to_string()]
    } else {
        Vec::new()
    }
}

enum PlainResolution {
    Matched {
        items: Vec<ResolvedCitationItem>,
        confidence: RelinkConfidence,
        score: f32,
        reason: String,
    },
    Ambiguous {
        candidate_keys: Vec<String>,
        reason: String,
    },
    Unmatched {
        reason: String,
    },
}

fn resolve_plain_candidate(
    cand: &PlainCandidate,
    marker_raw: &str,
    entries: &[BibEntry],
    ref_map: &HashMap<usize, RefListResolution>,
) -> PlainResolution {
    match &cand.kind {
        CandidateKind::Numeric(nums) => {
            if ref_map.is_empty() {
                return PlainResolution::Unmatched {
                    reason: format!(
                        "no in-document References/Bibliography list found to resolve numeric marker {marker_raw}"
                    ),
                };
            }
            let mut items = Vec::with_capacity(nums.len());
            let mut min_conf = RelinkConfidence::High;
            let mut min_score = 1.0f32;
            let mut reasons = Vec::new();
            for &n in nums {
                match ref_map.get(&n) {
                    Some(RefListResolution::Unique {
                        entry,
                        confidence,
                        score,
                        reason,
                    }) => {
                        if *confidence == RelinkConfidence::Medium {
                            min_conf = RelinkConfidence::Medium;
                        }
                        min_score = min_score.min(*score);
                        reasons.push(format!("[{n}] {reason}"));
                        items.push(ResolvedCitationItem {
                            entry: entry.clone(),
                            spec: CitationItemSpec {
                                key: entry.key.clone(),
                                ..Default::default()
                            },
                        });
                    }
                    Some(RefListResolution::Ambiguous {
                        candidate_keys,
                        reason,
                    }) => {
                        return PlainResolution::Ambiguous {
                            candidate_keys: candidate_keys.clone(),
                            reason: format!("reference [{n}] is ambiguous: {reason}"),
                        };
                    }
                    Some(RefListResolution::Unmatched { reason }) => {
                        return PlainResolution::Unmatched {
                            reason: format!("reference [{n}] unmatched: {reason}"),
                        };
                    }
                    None => {
                        return PlainResolution::Unmatched {
                            reason: format!("reference [{n}] not found in References list"),
                        };
                    }
                }
            }
            PlainResolution::Matched {
                items,
                confidence: min_conf,
                score: min_score,
                reason: reasons.join("; "),
            }
        }
        CandidateKind::AuthorYear(segs) => {
            let mut items = Vec::with_capacity(segs.len());
            let mut min_conf = RelinkConfidence::High;
            let mut min_score = 1.0f32;
            let mut reasons = Vec::new();

            for seg in segs {
                let target_a1 = normalize_surname(&seg.author1);
                let year_hits: Vec<&BibEntry> = entries
                    .iter()
                    .filter(|e| e.year.trim() == seg.year)
                    .filter(|e| {
                        let fa = normalize_surname(&e.first_author);
                        fa == target_a1 || fa.split_whitespace().last() == Some(target_a1.as_str())
                    })
                    .collect();

                if year_hits.is_empty() {
                    return PlainResolution::Unmatched {
                        reason: format!(
                            "no library entry matched author '{}' year {}",
                            seg.author1, seg.year
                        ),
                    };
                }

                let (chosen, conf, score, rsn) = match seg.kind {
                    AuthorPatternKind::TwoAuthors => {
                        let target_a2 = normalize_surname(seg.author2.as_deref().unwrap_or(""));
                        let exact_two: Vec<&BibEntry> = year_hits
                            .iter()
                            .copied()
                            .filter(|e| {
                                let auths = entry_authors_surnames(e);
                                auths.len() >= 2 && normalize_surname(&auths[1]) == target_a2
                            })
                            .collect();
                        if exact_two.len() == 1 {
                            (
                                exact_two[0],
                                RelinkConfidence::High,
                                0.96,
                                format!(
                                    "matched two-author citation ({} & {}, {})",
                                    seg.author1,
                                    seg.author2.as_deref().unwrap_or(""),
                                    seg.year
                                ),
                            )
                        } else if exact_two.len() > 1 {
                            return PlainResolution::Ambiguous {
                                candidate_keys: exact_two.iter().map(|e| e.key.clone()).collect(),
                                reason: format!(
                                    "{} entries matched {} & {} ({})",
                                    exact_two.len(),
                                    seg.author1,
                                    seg.author2.as_deref().unwrap_or(""),
                                    seg.year
                                ),
                            };
                        } else if year_hits.len() == 1
                            && entry_authors_surnames(year_hits[0]).len() <= 1
                        {
                            (
                                year_hits[0],
                                RelinkConfidence::Medium,
                                0.72,
                                format!(
                                    "matched first author + year ({}) with incomplete coauthor metadata",
                                    seg.year
                                ),
                            )
                        } else {
                            return PlainResolution::Unmatched {
                                reason: format!(
                                    "second author '{}' did not match candidate entries for {} {}",
                                    seg.author2.as_deref().unwrap_or(""),
                                    seg.author1,
                                    seg.year
                                ),
                            };
                        }
                    }
                    AuthorPatternKind::EtAl => {
                        let multi: Vec<&BibEntry> = year_hits
                            .iter()
                            .copied()
                            .filter(|e| entry_authors_surnames(e).len() >= 2)
                            .collect();
                        let pool = if !multi.is_empty() {
                            &multi
                        } else {
                            &year_hits
                        };
                        if pool.len() == 1 {
                            let acount = entry_authors_surnames(pool[0]).len();
                            if acount >= 3 {
                                (
                                    pool[0],
                                    RelinkConfidence::High,
                                    0.94,
                                    format!(
                                        "unique multi-author match for {} et al. ({})",
                                        seg.author1, seg.year
                                    ),
                                )
                            } else {
                                (
                                    pool[0],
                                    RelinkConfidence::Medium,
                                    0.80,
                                    format!(
                                        "unique first-author + year match for {} et al. ({})",
                                        seg.author1, seg.year
                                    ),
                                )
                            }
                        } else {
                            return PlainResolution::Ambiguous {
                                candidate_keys: pool.iter().map(|e| e.key.clone()).collect(),
                                reason: format!(
                                    "{} entries matched {} et al. ({})",
                                    pool.len(),
                                    seg.author1,
                                    seg.year
                                ),
                            };
                        }
                    }
                    AuthorPatternKind::Single => {
                        let single_auth: Vec<&BibEntry> = year_hits
                            .iter()
                            .copied()
                            .filter(|e| entry_authors_surnames(e).len() <= 1)
                            .collect();
                        let pool = if !single_auth.is_empty() {
                            &single_auth
                        } else {
                            &year_hits
                        };
                        if pool.len() == 1 {
                            (
                                pool[0],
                                RelinkConfidence::High,
                                0.90,
                                format!(
                                    "unique author + year match ({}, {})",
                                    seg.author1, seg.year
                                ),
                            )
                        } else {
                            return PlainResolution::Ambiguous {
                                candidate_keys: pool.iter().map(|e| e.key.clone()).collect(),
                                reason: format!(
                                    "{} entries matched ({}, {})",
                                    pool.len(),
                                    seg.author1,
                                    seg.year
                                ),
                            };
                        }
                    }
                };

                if conf == RelinkConfidence::Medium {
                    min_conf = RelinkConfidence::Medium;
                }
                min_score = min_score.min(score);
                reasons.push(rsn);
                items.push(ResolvedCitationItem {
                    entry: chosen.clone(),
                    spec: CitationItemSpec {
                        key: chosen.key.clone(),
                        locator: seg.locator.clone(),
                        label: seg.label.clone(),
                        prefix: seg.prefix.clone(),
                        suffix: None,
                        suppress_author: false,
                    },
                });
            }

            PlainResolution::Matched {
                items,
                confidence: min_conf,
                score: min_score,
                reason: reasons.join("; "),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::validate_citations;
    use serde_json::json;

    fn lib_entry(key: &str, author: &str, year: &str, rec: Option<&str>) -> BibEntry {
        let mut csl = json!({
            "id": format!("http://zotero.org/users/99/items/{key}"),
            "citation-key": key,
            "type": "article-journal",
            "title": format!("Title {key}"),
            "author": [{ "family": author }],
            "issued": { "date-parts": [[year.parse::<i64>().unwrap_or(2024)]] }
        });
        if let Some(rn) = rec {
            csl.as_object_mut()
                .unwrap()
                .insert("_record_number".to_string(), json!(rn));
        }
        BibEntry {
            key: key.to_string(),
            uri: format!("http://zotero.org/users/99/items/{key}"),
            title: format!("Title {key}"),
            first_author: author.to_string(),
            year: year.to_string(),
            csl_json: csl,
        }
    }

    #[test]
    fn upgrades_citekey_and_author_year_temp_markers_preserving_mustache_and_math() {
        let lib = vec![
            lib_entry("Smith2020", "Smith", "2020", Some("41")),
            lib_entry("Taylor2023", "Taylor", "2023", Some("72")),
        ];
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Template {{user_var}} stays, see [@Smith2020, p. 12; cf. @Taylor2023] and split {Smi</w:t></w:r><w:r><w:t>th, 2020 #41}.</w:t></w:r><m:oMath><m:r><m:t>{x}</m:t></m:r></m:oMath></w:p>"#,
            r#"<w:p><w:r><w:t>Unknown [@Missing2099] stays.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let (updated, rep) = upgrade_temp_citations(doc, &lib, false).unwrap();
        assert_eq!(rep.markers_upgraded, 2);
        assert_eq!(rep.warnings.len(), 1);
        assert!(updated.contains("{{user_var}}"));
        assert!(updated.contains("<m:oMath><m:r><m:t>{x}</m:t></m:r></m:oMath>"));
        assert!(updated.contains("[@Missing2099]"));
        assert!(!updated.contains("[@Smith2020"));
        assert!(!updated.contains("{Smith, 2020 #41}"));
        assert!(updated.contains("ADDIN ZOTERO_ITEM CSL_CITATION"));

        let idx = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(idx.fields.len(), 2);
        assert!(validate_citations(&updated, &idx).is_ok());
    }

    fn lib_entry_authors(
        key: &str,
        authors: &[&str],
        year: &str,
        title: &str,
        doi: &str,
    ) -> BibEntry {
        let author_objs: Vec<Value> = authors.iter().map(|a| json!({ "family": a })).collect();
        let csl = json!({
            "id": format!("http://zotero.org/users/99/items/{key}"),
            "citation-key": key,
            "type": "article-journal",
            "title": title,
            "author": author_objs,
            "DOI": doi,
            "issued": { "date-parts": [[year.parse::<i64>().unwrap_or(2024)]] }
        });
        BibEntry {
            key: key.to_string(),
            uri: format!("http://zotero.org/users/99/items/{key}"),
            title: title.to_string(),
            first_author: authors.first().copied().unwrap_or("Unknown").to_string(),
            year: year.to_string(),
            csl_json: csl,
        }
    }

    #[test]
    fn relink_plain_citations_matches_author_year_numbered_refs_skips_ambiguous_and_preserves_live()
    {
        let entries = vec![
            lib_entry_authors(
                "Smith2020",
                &["Smith", "Jones", "Taylor"],
                "2020",
                "Tropical Circulation Trends in Coupled Models",
                "10.1038/s41558-020-0001",
            ),
            lib_entry_authors(
                "ChenWu2022",
                &["Chen", "Wu"],
                "2022",
                "Subpolar Gyre Heat Transport",
                "10.1029/2022GL0001",
            ),
            lib_entry_authors(
                "Lee2021a",
                &["Lee"],
                "2021",
                "First Paper on Boundary Layers",
                "10.1000/lee.2021a",
            ),
            lib_entry_authors(
                "Lee2021b",
                &["Lee"],
                "2021",
                "Second Paper on Boundary Layers",
                "10.1000/lee.2021b",
            ),
            lib_entry_authors(
                "Existing2019",
                &["Garcia"],
                "2019",
                "Existing Live Citation Work",
                "10.1000/garcia.2019",
            ),
        ];

        let live_field = ZoteroLiveBuilder::build_field_xml(
            "cidLive1",
            &[entries[4].clone()],
            "(Garcia, 2019)",
            false,
        )
        .unwrap();

        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t xml:space="preserve">Earlier work (Smith et al., 2020) and (Chen &amp; Wu, 2022) showed shifts, also see [1] and [1,2].</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t xml:space="preserve">Superscript ref</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r><w:r><w:t xml:space="preserve"> plus ambiguous (Lee, 2021) and unmatched (Unknown, 2099).</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t xml:space="preserve">Live stays: </w:t></w:r>{live}</w:p>"#,
                r#"<w:p><w:r><w:t>References</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>[1] Smith, A., Jones, B., &amp; Taylor, C. (2020). Tropical Circulation Trends in Coupled Models. doi:10.1038/s41558-020-0001</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>[2] Chen, W. &amp; Wu, H. (2022). Subpolar Gyre Heat Transport.</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            live = live_field
        );

        // 1. Dry run returns staged XML preview while keeping markers_relinked == 0 and applied == false
        let (dry_xml, dry_rep) = relink_plain_citations(&doc, &entries, true).unwrap();
        assert_ne!(dry_xml, doc);
        assert!(dry_xml.contains("ADDIN ZOTERO_ITEM CSL_CITATION"));
        assert!(dry_rep.dry_run);
        assert_eq!(dry_rep.references_parsed, 2);
        assert_eq!(dry_rep.markers_scanned, 7);
        assert_eq!(dry_rep.markers_relinked, 0);
        assert_eq!(dry_rep.high_confidence, 5);
        assert_eq!(dry_rep.ambiguous, 1);
        assert_eq!(dry_rep.unmatched, 1);
        assert!(
            dry_rep
                .items
                .iter()
                .all(|it| !it.applied && it.citation_id.is_none())
        );

        // 2. Apply mode splices valid Zotero fields, skips ambiguous/unmatched, preserves live field & References list
        let (applied_xml, rep) = relink_plain_citations(&doc, &entries, false).unwrap();
        assert!(!rep.dry_run);
        assert_eq!(rep.markers_relinked, 5);
        assert_eq!(rep.ambiguous, 1);
        assert_eq!(rep.unmatched, 1);
        assert!(applied_xml.contains("cidLive1"));
        assert!(applied_xml.contains("(Lee, 2021)"));
        assert!(applied_xml.contains("(Unknown, 2099)"));
        assert!(applied_xml.contains("[1] Smith, A."));
        assert!(!applied_xml.contains("Earlier work (Smith et al., 2020)"));
        assert!(!applied_xml.contains("see [1] and [1,2]."));

        let amb = rep
            .items
            .iter()
            .find(|it| it.marker == "(Lee, 2021)")
            .unwrap();
        assert_eq!(amb.confidence, RelinkConfidence::Ambiguous);
        assert_eq!(amb.candidate_keys, vec!["Lee2021a", "Lee2021b"]);
        assert!(!amb.applied);

        let idx = DocumentIndex::parse(&applied_xml).unwrap();
        // 5 newly relinked + 1 preserved live field = 6 valid Zotero fields
        assert_eq!(idx.fields.len(), 6);
        assert!(validate_citations(&applied_xml, &idx).is_ok());
    }

    #[test]
    fn relink_plain_citations_skips_numeric_without_references_and_ignores_unit_superscripts() {
        let entries = vec![lib_entry_authors(
            "Smith2020",
            &["Smith"],
            "2020",
            "Atmospheric Dynamics",
            "10.1000/smith.2020",
        )];
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Flux is 10</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r><w:r><w:t> m</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r><w:r><w:t> and [1] without reference list, plus (in 2020).</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let (out, rep) = relink_plain_citations(doc, &entries, false).unwrap();
        assert_eq!(out, doc);
        assert_eq!(rep.markers_relinked, 0);
        assert_eq!(rep.markers_scanned, 1);
        assert_eq!(rep.unmatched, 1);
        assert_eq!(rep.items[0].marker, "[1]");
        assert_eq!(rep.items[0].confidence, RelinkConfidence::Unmatched);
    }

    #[test]
    fn relink_plain_citations_handles_utf8_cjk_accented_authors_and_caption_without_panic() {
        let zhang = parse_parenthetical_author_year("张三, 2020").unwrap();
        assert_eq!(zhang.len(), 1);
        assert_eq!(zhang[0].author1, "张三");
        assert_eq!(zhang[0].year, "2020");
        assert!(zhang[0].kind == AuthorPatternKind::Single);

        let zhang_et_al = parse_parenthetical_author_year("张三等, 2020").unwrap();
        assert_eq!(zhang_et_al.len(), 1);
        assert_eq!(zhang_et_al[0].author1, "张三");
        assert_eq!(zhang_et_al[0].year, "2020");
        assert!(zhang_et_al[0].kind == AuthorPatternKind::EtAl);

        let jose = parse_parenthetical_author_year("José, 2020").unwrap();
        assert_eq!(jose.len(), 1);
        assert_eq!(jose[0].author1, "José");
        assert_eq!(jose[0].year, "2020");
        assert_eq!(normalize_surname("Jose\u{0301}"), "jose");

        let muller = parse_parenthetical_author_year("Müller, 2020").unwrap();
        assert_eq!(muller.len(), 1);
        assert_eq!(muller[0].author1, "Müller");
        assert_eq!(muller[0].year, "2020");

        assert!(parse_parenthetical_author_year("Figure 1: 示意图ab").is_none());

        let entries = vec![
            lib_entry_authors(
                "Zhang2020",
                &["张三", "李四", "王五"],
                "2020",
                "中文测试论文",
                "",
            ),
            lib_entry_authors("Jose2020", &["José"], "2020", "Accented Study", ""),
            lib_entry_authors("Muller2020", &["Müller"], "2020", "Umlaut Study", ""),
        ];
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">研究显示 (张三, 2020) 与 (张三等, 2020)，以及 (José, 2020) 和 (Müller, 2020)，见 (Figure 1: 示意图ab)。</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let (updated, rep) = relink_plain_citations(doc, &entries, false).unwrap();
        assert_eq!(rep.markers_relinked, 4);
        assert!(updated.contains("(Figure 1: 示意图ab)"));
        let idx = DocumentIndex::parse(&updated).unwrap();
        assert_eq!(idx.fields.len(), 4);
        assert!(validate_citations(&updated, &idx).is_ok());
    }
}
