use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use wordx_span::{
    DocumentIndex, EditableCluster, PatchSet, escape_xml_text, extract_editable_clusters,
    extract_para_style_template, space_preserve_attr,
};

use crate::CiteError;
use crate::backend::{
    BibEntry, CitationItemSpec, ResolvedCitationItem, ZoteroLiveBuilder, generate_citation_id,
    resolved_item_to_citation_item,
};
use crate::bib_sync::format_author_year_items;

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

            let clusters = extract_editable_clusters(xml, para.span)?;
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
                            let wrapped_field = if let Some(ref ins) = cluster.ins_wrapper {
                                format!("</w:ins>{field_xml}{}", ins.open_tag)
                            } else {
                                field_xml
                            };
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
            let new_xml = patches.apply(xml)?;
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

fn collect_note_spans(part_name: &str, xml: &str) -> Vec<(u64, usize, usize)> {
    let tag = if part_name == "word/footnotes.xml" {
        "footnote"
    } else if part_name == "word/endnotes.xml" {
        "endnote"
    } else {
        return Vec::new();
    };
    let open_pfx = format!("<w:{tag} ");
    let close_tag = format!("</w:{tag}>");
    let mut spans = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = xml[pos..].find(&open_pfx) {
        let start = pos + rel;
        let Some(gt_rel) = xml[start..].find('>') else {
            break;
        };
        let open_end = start + gt_rel + 1;
        let open_slice = &xml[start..open_end];
        let id = open_slice.find("w:id=\"").and_then(|s| {
            let after = &open_slice[s + 6..];
            after.find('"').and_then(|e| after[..e].parse::<u64>().ok())
        });
        let Some(close_rel) = xml[open_end..].find(&close_tag) else {
            break;
        };
        let end = open_end + close_rel + close_tag.len();
        if let Some(nid) = id {
            spans.push((nid, start, end));
        }
        pos = end;
    }
    spans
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
}
