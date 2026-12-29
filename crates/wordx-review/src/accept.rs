use std::collections::{BTreeMap, HashMap, HashSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{ByteSpan, DocumentIndex, PatchSet, verify_well_formed_xml};

use crate::ReviewError;
use crate::stats::is_cjk_ideograph;

/// Warning or structural hazard detected during simulated or actual revision acceptance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptHazard {
    pub code: String,
    pub para_idx: Option<usize>,
    pub message: String,
    pub snippet: String,
}

/// Summary returned by `accept_all_revisions` and `accept_revisions`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AcceptReport {
    pub ins_unwrapped: usize,
    pub del_removed: usize,
    pub prop_changes_removed: usize,
    pub comments_stripped: usize,
    #[serde(default)]
    pub para_breaks_merged: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts_updated: Vec<String>,
    pub hazards: Vec<AcceptHazard>,
}

/// Summary returned by `reject_revisions`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RejectReport {
    pub ins_removed: usize,
    pub del_restored: usize,
    pub prop_changes_removed: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts_updated: Vec<String>,
    pub hazards: Vec<AcceptHazard>,
}

/// Metadata for a single Track Changes entry (`<w:ins>`, `<w:del>`, or `*PrChange`) in an OOXML part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionEntry {
    pub id: String,
    pub kind: String,
    pub author: String,
    pub date: String,
    pub para_idx: Option<usize>,
    pub text: String,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
}

/// Filter selecting Track Changes revisions by `w:id` and/or `w:author`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionFilter {
    pub ids: Vec<String>,
    pub author: Option<String>,
}

impl RevisionFilter {
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty() && self.author.is_none()
    }

    pub fn matches(&self, id: &str, author: &str) -> bool {
        if self.is_empty() {
            return true;
        }
        let id_ok = self.ids.is_empty() || self.ids.iter().any(|x| x == id);
        let author_ok = self.author.as_deref().is_none_or(|a| a == author);
        id_ok && author_ok
    }
}

/// Per-author Track Changes breakdown and word-count delta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorRevisionSummary {
    pub author: String,
    pub total_revisions: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub moves_from: usize,
    pub moves_to: usize,
    pub format_changes: usize,
    pub added_words: usize,
    pub deleted_words: usize,
    pub net_words: i64,
}

/// Paragraph-level Track Changes hotspot entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionHotspot {
    pub para_idx: usize,
    pub location: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    pub total_revisions: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub moves_from: usize,
    pub moves_to: usize,
    pub format_changes: usize,
    pub added_words: usize,
    pub deleted_words: usize,
    pub net_words: i64,
    pub authors: Vec<String>,
}

/// Aggregated Track Changes summary with per-author word deltas and top paragraph hotspots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionSummaryReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_filter: Option<String>,
    pub total_revisions: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub moves_from: usize,
    pub moves_to: usize,
    pub format_changes: usize,
    pub added_words: usize,
    pub deleted_words: usize,
    pub net_words: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts_scanned: Vec<String>,
    pub by_author: Vec<AuthorRevisionSummary>,
    pub hotspots: Vec<RevisionHotspot>,
}

fn count_revision_words(text: &str) -> usize {
    let mut words = 0usize;
    let mut in_en_word = false;
    for ch in text.chars() {
        if is_cjk_ideograph(ch) {
            if in_en_word {
                words += 1;
                in_en_word = false;
            }
            words += 1;
        } else if ch.is_alphanumeric() {
            in_en_word = true;
        } else if matches!(ch, '\'' | '\u{2019}' | '-') && in_en_word {
            // Keep internal hyphens and apostrophes joined within a single word token.
        } else if in_en_word {
            words += 1;
            in_en_word = false;
        }
    }
    if in_en_word {
        words += 1;
    }
    words
}

/// Summarizes Track Changes revisions across `word/document.xml` with per-author
/// counts, word-count deltas, and paragraph hotspots.
pub fn summarize_revisions(
    doc_xml: &str,
    index: &DocumentIndex,
    author_filter: Option<&str>,
) -> RevisionSummaryReport {
    let entries = list_revisions(doc_xml, index);
    summarize_revision_entries(&entries, author_filter, None)
}

/// Summarizes Track Changes revisions across multiple OOXML parts (`word/document.xml`,
/// `word/footnotes.xml`, `word/endnotes.xml`, `word/header*.xml`, `word/footer*.xml`).
pub fn summarize_revisions_in_parts(
    parts: &[(&str, &str)],
    author_filter: Option<&str>,
) -> Result<RevisionSummaryReport, ReviewError> {
    let entries = list_revisions_in_parts(parts)?;
    let scanned: Vec<String> = parts.iter().map(|(name, _)| (*name).to_string()).collect();
    Ok(summarize_revision_entries(
        &entries,
        author_filter,
        Some(scanned),
    ))
}

fn summarize_revision_entries(
    entries: &[RevisionEntry],
    author_filter: Option<&str>,
    parts_scanned: Option<Vec<String>>,
) -> RevisionSummaryReport {
    #[derive(Default)]
    struct Bucket {
        insertions: usize,
        deletions: usize,
        moves_from: usize,
        moves_to: usize,
        format_changes: usize,
        added_words: usize,
        deleted_words: usize,
        authors: HashSet<String>,
    }

    let clean_filter = author_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let mut author_buckets: BTreeMap<String, Bucket> = BTreeMap::new();
    let mut para_buckets: BTreeMap<(Option<String>, usize), Bucket> = BTreeMap::new();

    let mut total_ins = 0usize;
    let mut total_del = 0usize;
    let mut total_mf = 0usize;
    let mut total_mt = 0usize;
    let mut total_fmt = 0usize;
    let mut total_added_words = 0usize;
    let mut total_deleted_words = 0usize;

    for e in entries {
        if let Some(ref af) = clean_filter {
            if !e.author.trim().eq_ignore_ascii_case(af) {
                continue;
            }
        }

        let (ins, del, mf, mt, fmt, add_w, del_w) = match e.kind.as_str() {
            "ins" => (
                1usize,
                0usize,
                0usize,
                0usize,
                0usize,
                count_revision_words(&e.text),
                0usize,
            ),
            "del" => (0, 1, 0, 0, 0, 0, count_revision_words(&e.text)),
            "moveFrom" => (0, 0, 1, 0, 0, 0, 0),
            "moveTo" => (0, 0, 0, 1, 0, 0, 0),
            "rPrChange" | "pPrChange" | "sectPrChange" | "tblPrChange" | "tcPrChange"
            | "trPrChange" | "tblGridChange" | "numberingChange" | "cellMerge" => {
                (0, 0, 0, 0, 1, 0, 0)
            }
            "cellIns" => (1, 0, 0, 0, 0, 0, 0),
            "cellDel" => (0, 1, 0, 0, 0, 0, 0),
            // Range start markers accompany moveFrom/moveTo containers; skip to avoid double-counting.
            _ => continue,
        };

        total_ins += ins;
        total_del += del;
        total_mf += mf;
        total_mt += mt;
        total_fmt += fmt;
        total_added_words += add_w;
        total_deleted_words += del_w;

        let author_name = if e.author.trim().is_empty() {
            "Unknown".to_string()
        } else {
            e.author.trim().to_string()
        };
        let ab = author_buckets.entry(author_name.clone()).or_default();
        ab.insertions += ins;
        ab.deletions += del;
        ab.moves_from += mf;
        ab.moves_to += mt;
        ab.format_changes += fmt;
        ab.added_words += add_w;
        ab.deleted_words += del_w;

        if let Some(p_idx) = e.para_idx {
            let pb = para_buckets.entry((e.part.clone(), p_idx)).or_default();
            pb.insertions += ins;
            pb.deletions += del;
            pb.moves_from += mf;
            pb.moves_to += mt;
            pb.format_changes += fmt;
            pb.added_words += add_w;
            pb.deleted_words += del_w;
            pb.authors.insert(author_name);
        }
    }

    let mut by_author: Vec<AuthorRevisionSummary> = author_buckets
        .into_iter()
        .map(|(author, b)| {
            let total = b.insertions + b.deletions + b.moves_from + b.moves_to + b.format_changes;
            AuthorRevisionSummary {
                author,
                total_revisions: total,
                insertions: b.insertions,
                deletions: b.deletions,
                moves_from: b.moves_from,
                moves_to: b.moves_to,
                format_changes: b.format_changes,
                added_words: b.added_words,
                deleted_words: b.deleted_words,
                net_words: b.added_words as i64 - b.deleted_words as i64,
            }
        })
        .collect();
    by_author.sort_by(|a, b| {
        b.total_revisions
            .cmp(&a.total_revisions)
            .then_with(|| a.author.cmp(&b.author))
    });

    let mut hotspots: Vec<RevisionHotspot> = para_buckets
        .into_iter()
        .map(|((part, para_idx), b)| {
            let total = b.insertions + b.deletions + b.moves_from + b.moves_to + b.format_changes;
            let mut authors: Vec<String> = b.authors.into_iter().collect();
            authors.sort();
            let location = match part.as_deref() {
                None | Some("word/document.xml") => format!("p{para_idx}"),
                Some(p) => format!("{p}:p{para_idx}"),
            };
            RevisionHotspot {
                para_idx,
                location,
                part,
                total_revisions: total,
                insertions: b.insertions,
                deletions: b.deletions,
                moves_from: b.moves_from,
                moves_to: b.moves_to,
                format_changes: b.format_changes,
                added_words: b.added_words,
                deleted_words: b.deleted_words,
                net_words: b.added_words as i64 - b.deleted_words as i64,
                authors,
            }
        })
        .collect();
    hotspots.sort_by(|a, b| {
        b.total_revisions
            .cmp(&a.total_revisions)
            .then_with(|| a.part.cmp(&b.part))
            .then_with(|| a.para_idx.cmp(&b.para_idx))
    });
    hotspots.truncate(15);

    let total_revisions = total_ins + total_del + total_mf + total_mt + total_fmt;
    RevisionSummaryReport {
        author_filter: clean_filter,
        total_revisions,
        insertions: total_ins,
        deletions: total_del,
        moves_from: total_mf,
        moves_to: total_mt,
        format_changes: total_fmt,
        added_words: total_added_words,
        deleted_words: total_deleted_words,
        net_words: total_added_words as i64 - total_deleted_words as i64,
        parts_scanned: parts_scanned.unwrap_or_default(),
        by_author,
        hotspots,
    }
}

/// Renders a `RevisionSummaryReport` into clean Markdown tables for review triage.
pub fn format_revision_summary_markdown(report: &RevisionSummaryReport) -> String {
    let mut out = String::from("# Revision Summary\n\n");
    if let Some(ref af) = report.author_filter {
        out.push_str(&format!("- Author filter: **{af}**\n"));
    }
    let net_prefix = if report.net_words > 0 { "+" } else { "" };
    out.push_str(&format!(
        "- Total revisions: **{}** (`+{}` ins, `-{}` del, `{}` moveFrom, `{}` moveTo, `{}` format)\n",
        report.total_revisions,
        report.insertions,
        report.deletions,
        report.moves_from,
        report.moves_to,
        report.format_changes
    ));
    out.push_str(&format!(
        "- Word delta: `+{} / -{} ({}{} net)`\n",
        report.added_words, report.deleted_words, net_prefix, report.net_words
    ));

    if !report.by_author.is_empty() {
        out.push_str("\n## By Author\n\n");
        out.push_str("| Author | Revisions | Ins | Del | MoveFrom | MoveTo | Format | +Words | -Words | Net |\n");
        out.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
        for a in &report.by_author {
            let np = if a.net_words > 0 { "+" } else { "" };
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {}{} |\n",
                a.author.replace('|', "\\|"),
                a.total_revisions,
                a.insertions,
                a.deletions,
                a.moves_from,
                a.moves_to,
                a.format_changes,
                a.added_words,
                a.deleted_words,
                np,
                a.net_words,
            ));
        }
    }

    if !report.hotspots.is_empty() {
        out.push_str("\n## Paragraph Hotspots\n\n");
        out.push_str(
            "| Location | Revisions | Ins | Del | Moves | Format | Net Words | Authors |\n",
        );
        out.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |\n");
        for h in &report.hotspots {
            let np = if h.net_words > 0 { "+" } else { "" };
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} | {}{} | {} |\n",
                h.location,
                h.total_revisions,
                h.insertions,
                h.deletions,
                h.moves_from + h.moves_to,
                h.format_changes,
                np,
                h.net_words,
                h.authors.join(", ").replace('|', "\\|"),
            ));
        }
    }

    out
}

const PROP_CHANGE_TAGS: &[&str] = &[
    "w:rPrChange",
    "w:pPrChange",
    "w:sectPrChange",
    "w:tblPrChange",
    "w:tcPrChange",
    "w:trPrChange",
    "w:tblGridChange",
    "w:numberingChange",
    "w:cellMerge",
];

fn extract_rev_attrs(e: &quick_xml::events::BytesStart<'_>) -> (String, String, String) {
    let mut id = String::new();
    let mut author = String::new();
    let mut date = String::new();
    for attr in e.attributes().flatten() {
        let v = wordx_span::decode_attr_lossy(&attr);
        match attr.key.as_ref() {
            "w:id" => id = v,
            "w:author" => author = v,
            "w:date" => date = v,
            _ => {}
        }
    }
    (id, author, date)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RevKind {
    Ins,
    Del,
    MoveFrom,
    MoveTo,
    PropChange,
}

#[derive(Debug, Clone)]
struct RevFrame {
    kind: RevKind,
    open_span: ByteSpan,
    matched: bool,
    ancestor_deleting: bool,
    id: String,
}

fn prop_change_kind_name(tag: &str) -> Option<&'static str> {
    match tag {
        "w:rPrChange" => Some("rPrChange"),
        "w:pPrChange" => Some("pPrChange"),
        "w:sectPrChange" => Some("sectPrChange"),
        "w:tblPrChange" => Some("tblPrChange"),
        "w:tcPrChange" => Some("tcPrChange"),
        "w:trPrChange" => Some("trPrChange"),
        "w:tblGridChange" => Some("tblGridChange"),
        "w:numberingChange" => Some("numberingChange"),
        "w:cellMerge" => Some("cellMerge"),
        _ => None,
    }
}

fn enclosing_pr_tag_for_change(change_tag: &str) -> Option<&'static str> {
    match change_tag {
        "w:rPrChange" => Some("w:rPr"),
        "w:pPrChange" => Some("w:pPr"),
        "w:sectPrChange" => Some("w:sectPr"),
        "w:tblPrChange" => Some("w:tblPr"),
        "w:tcPrChange" => Some("w:tcPr"),
        "w:trPrChange" => Some("w:trPr"),
        "w:tblGridChange" => Some("w:tblGrid"),
        _ => None,
    }
}

/// Lists all `<w:ins>`, `<w:del>`, and property change (`*PrChange`) revisions in
/// `word/document.xml` in document order, tracking `parent_id` across nested revisions.
pub fn list_revisions(doc_xml: &str, _index: &DocumentIndex) -> Vec<RevisionEntry> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    struct ListFrame {
        slot: usize,
        id: String,
        kind: RevKind,
    }

    let mut slots: Vec<Option<RevisionEntry>> = Vec::new();
    let mut rev_stack: Vec<ListFrame> = Vec::new();
    let mut p_stack: Vec<usize> = Vec::new();
    let mut next_para_idx = 0usize;
    let mut fallback_depth = 0usize;
    let mut prop_snapshot_depth = 0usize;
    let mut in_wt = false;
    let mut in_del_text = false;

    let push_rev_list_text = |rev_stack: &[ListFrame],
                              slots: &mut [Option<RevisionEntry>],
                              in_wt: bool,
                              in_del_text: bool,
                              txt: &str| {
        if in_wt {
            if let Some(active) = rev_stack
                .iter()
                .rev()
                .find(|r| matches!(r.kind, RevKind::Ins | RevKind::MoveTo | RevKind::MoveFrom))
            {
                if let Some(Some(entry)) = slots.get_mut(active.slot) {
                    entry.text.push_str(txt);
                }
            }
        } else if in_del_text {
            if let Some(active) = rev_stack
                .iter()
                .rev()
                .find(|r| matches!(r.kind, RevKind::Del | RevKind::MoveFrom))
            {
                if let Some(Some(entry)) = slots.get_mut(active.slot) {
                    entry.text.push_str(txt);
                }
            }
        }
    };

    loop {
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(e) => e,
        };

        match ev {
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if prop_snapshot_depth > 0 {
                    if PROP_CHANGE_TAGS.contains(&qn.as_ref()) {
                        prop_snapshot_depth += 1;
                    }
                    continue;
                }
                if let Some(pk) = prop_change_kind_name(qn.as_ref()) {
                    let (id, author, date) = extract_rev_attrs(e);
                    let parent_id = rev_stack
                        .last()
                        .and_then(|f| (!f.id.is_empty()).then(|| f.id.clone()));
                    let slot = slots.len();
                    slots.push(Some(RevisionEntry {
                        id: id.clone(),
                        kind: pk.to_string(),
                        author,
                        date,
                        para_idx: p_stack.last().copied(),
                        text: String::new(),
                        parent_id,
                        part: None,
                    }));
                    rev_stack.push(ListFrame {
                        slot,
                        id,
                        kind: RevKind::PropChange,
                    });
                    prop_snapshot_depth = 1;
                    continue;
                }
                match qn.as_ref() {
                    "w:p" => {
                        p_stack.push(next_para_idx);
                        next_para_idx += 1;
                    }
                    "w:ins" | "w:del" | "w:moveFrom" | "w:moveTo" => {
                        let (rev_kind, kind_str) = match qn.as_ref() {
                            "w:ins" => (RevKind::Ins, "ins"),
                            "w:del" => (RevKind::Del, "del"),
                            "w:moveFrom" => (RevKind::MoveFrom, "moveFrom"),
                            _ => (RevKind::MoveTo, "moveTo"),
                        };
                        let (id, author, date) = extract_rev_attrs(e);
                        let parent_id = rev_stack
                            .last()
                            .and_then(|f| (!f.id.is_empty()).then(|| f.id.clone()));
                        let slot = slots.len();
                        slots.push(Some(RevisionEntry {
                            id: id.clone(),
                            kind: kind_str.to_string(),
                            author,
                            date,
                            para_idx: p_stack.last().copied(),
                            text: String::new(),
                            parent_id,
                            part: None,
                        }));
                        rev_stack.push(ListFrame {
                            slot,
                            id,
                            kind: rev_kind,
                        });
                    }
                    "w:moveFromRangeStart" | "w:moveToRangeStart" | "w:cellIns" | "w:cellDel" => {
                        let kind = match qn.as_ref() {
                            "w:moveFromRangeStart" => "moveFromRangeStart",
                            "w:moveToRangeStart" => "moveToRangeStart",
                            "w:cellIns" => "cellIns",
                            _ => "cellDel",
                        };
                        let (id, author, date) = extract_rev_attrs(e);
                        let parent_id = rev_stack
                            .last()
                            .and_then(|f| (!f.id.is_empty()).then(|| f.id.clone()));
                        slots.push(Some(RevisionEntry {
                            id,
                            kind: kind.to_string(),
                            author,
                            date,
                            para_idx: p_stack.last().copied(),
                            text: String::new(),
                            parent_id,
                            part: None,
                        }));
                    }
                    "w:t" => in_wt = true,
                    "w:delText" => in_del_text = true,
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if fallback_depth > 0 || prop_snapshot_depth > 0 {
                    continue;
                }
                if let Some(pk) = prop_change_kind_name(qn.as_ref()) {
                    let (id, author, date) = extract_rev_attrs(e);
                    let parent_id = rev_stack
                        .last()
                        .and_then(|f| (!f.id.is_empty()).then(|| f.id.clone()));
                    slots.push(Some(RevisionEntry {
                        id,
                        kind: pk.to_string(),
                        author,
                        date,
                        para_idx: p_stack.last().copied(),
                        text: String::new(),
                        parent_id,
                        part: None,
                    }));
                    continue;
                }
                match qn.as_ref() {
                    "w:p" => {
                        next_para_idx += 1;
                    }
                    "w:ins"
                    | "w:del"
                    | "w:moveFrom"
                    | "w:moveTo"
                    | "w:moveFromRangeStart"
                    | "w:moveToRangeStart"
                    | "w:cellIns"
                    | "w:cellDel" => {
                        let kind = match qn.as_ref() {
                            "w:ins" => "ins",
                            "w:del" => "del",
                            "w:moveFrom" => "moveFrom",
                            "w:moveTo" => "moveTo",
                            "w:moveFromRangeStart" => "moveFromRangeStart",
                            "w:moveToRangeStart" => "moveToRangeStart",
                            "w:cellIns" => "cellIns",
                            _ => "cellDel",
                        };
                        let (id, author, date) = extract_rev_attrs(e);
                        let parent_id = rev_stack
                            .last()
                            .and_then(|f| (!f.id.is_empty()).then(|| f.id.clone()));
                        slots.push(Some(RevisionEntry {
                            id,
                            kind: kind.to_string(),
                            author,
                            date,
                            para_idx: p_stack.last().copied(),
                            text: String::new(),
                            parent_id,
                            part: None,
                        }));
                    }
                    _ => {}
                }
            }
            Event::Text(ref e) => {
                if fallback_depth > 0 || prop_snapshot_depth > 0 {
                    continue;
                }
                let txt = e.xml10_content();
                push_rev_list_text(&rev_stack, &mut slots, in_wt, in_del_text, &txt);
            }
            Event::GeneralRef(ref e) => {
                if fallback_depth > 0 || prop_snapshot_depth > 0 {
                    continue;
                }
                if let Ok(txt) = wordx_span::decode_general_ref(e) {
                    push_rev_list_text(&rev_stack, &mut slots, in_wt, in_del_text, &txt);
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if prop_snapshot_depth > 0 {
                    if PROP_CHANGE_TAGS.contains(&qn.as_ref()) {
                        prop_snapshot_depth -= 1;
                        if prop_snapshot_depth == 0 {
                            if let Some(pos) = rev_stack
                                .iter()
                                .rposition(|r| r.kind == RevKind::PropChange)
                            {
                                rev_stack.remove(pos);
                            }
                        }
                    }
                    continue;
                }
                match qn.as_ref() {
                    "w:p" => {
                        p_stack.pop();
                    }
                    "w:ins" => {
                        if let Some(pos) = rev_stack.iter().rposition(|r| r.kind == RevKind::Ins) {
                            rev_stack.remove(pos);
                        }
                    }
                    "w:del" => {
                        if let Some(pos) = rev_stack.iter().rposition(|r| r.kind == RevKind::Del) {
                            rev_stack.remove(pos);
                        }
                    }
                    "w:moveFrom" => {
                        if let Some(pos) =
                            rev_stack.iter().rposition(|r| r.kind == RevKind::MoveFrom)
                        {
                            rev_stack.remove(pos);
                        }
                    }
                    "w:moveTo" => {
                        if let Some(pos) = rev_stack.iter().rposition(|r| r.kind == RevKind::MoveTo)
                        {
                            rev_stack.remove(pos);
                        }
                    }
                    "w:t" => in_wt = false,
                    "w:delText" => in_del_text = false,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    slots.into_iter().flatten().collect()
}

/// Returns `true` for OOXML body/note/header/footer XML parts supported by multi-part review operations.
pub fn is_review_xml_part(part_name: &str) -> bool {
    part_name == "word/document.xml"
        || part_name == "word/footnotes.xml"
        || part_name == "word/endnotes.xml"
        || ((part_name.starts_with("word/header") || part_name.starts_with("word/footer"))
            && part_name.ends_with(".xml"))
}

/// Lists Track Changes revisions across multiple OOXML parts (`word/document.xml`,
/// `word/footnotes.xml`, `word/endnotes.xml`, `word/header*.xml`, `word/footer*.xml`),
/// populating `entry.part` on every returned entry.
pub fn list_revisions_in_parts(parts: &[(&str, &str)]) -> Result<Vec<RevisionEntry>, ReviewError> {
    let mut all = Vec::new();
    for (part_name, xml) in parts {
        let idx = DocumentIndex::parse(xml)?;
        let mut entries = list_revisions(xml, &idx);
        for e in &mut entries {
            e.part = Some((*part_name).to_string());
        }
        all.extend(entries);
    }
    Ok(all)
}

/// Accepts matching Track Changes across multiple OOXML parts (`document.xml`, `footnotes.xml`,
/// `endnotes.xml`, `header*.xml`, `footer*.xml`), returning `(updated_parts, aggregated_report)`.
pub fn accept_revisions_in_parts(
    parts: &[(&str, &str)],
    filter: &RevisionFilter,
) -> Result<(Vec<(String, String)>, AcceptReport), ReviewError> {
    let mut updated_parts = Vec::new();
    let mut total = AcceptReport::default();

    for (part_name, xml) in parts {
        let idx = DocumentIndex::parse(xml)?;
        let (updated, rep) = accept_revisions(xml, &idx, filter)?;
        let changed = updated != *xml
            || rep.ins_unwrapped > 0
            || rep.del_removed > 0
            || rep.prop_changes_removed > 0
            || rep.para_breaks_merged > 0;
        if changed {
            updated_parts.push(((*part_name).to_string(), updated));
            total.parts_updated.push((*part_name).to_string());
        }
        total.ins_unwrapped += rep.ins_unwrapped;
        total.del_removed += rep.del_removed;
        total.prop_changes_removed += rep.prop_changes_removed;
        total.comments_stripped += rep.comments_stripped;
        total.para_breaks_merged += rep.para_breaks_merged;
        total.hazards.extend(rep.hazards);
    }

    Ok((updated_parts, total))
}

/// Rejects matching Track Changes across multiple OOXML parts (`document.xml`, `footnotes.xml`,
/// `endnotes.xml`, `header*.xml`, `footer*.xml`), returning `(updated_parts, aggregated_report)`.
pub fn reject_revisions_in_parts(
    parts: &[(&str, &str)],
    filter: &RevisionFilter,
    reject_all: bool,
) -> Result<(Vec<(String, String)>, RejectReport), ReviewError> {
    if !reject_all && filter.is_empty() {
        return Err(ReviewError::Edit(
            "must specify revision ids, author, or reject_all=true".to_string(),
        ));
    }

    let mut updated_parts = Vec::new();
    let mut total = RejectReport::default();

    for (part_name, xml) in parts {
        let idx = DocumentIndex::parse(xml)?;
        let (updated, rep) = reject_revisions(xml, &idx, filter, reject_all)?;
        let changed = updated != *xml
            || rep.ins_removed > 0
            || rep.del_restored > 0
            || rep.prop_changes_removed > 0;
        if changed {
            updated_parts.push(((*part_name).to_string(), updated));
            total.parts_updated.push((*part_name).to_string());
        }
        total.ins_removed += rep.ins_removed;
        total.del_restored += rep.del_restored;
        total.prop_changes_removed += rep.prop_changes_removed;
        total.hazards.extend(rep.hazards);
    }

    Ok((updated_parts, total))
}

/// Strips `<w:commentRangeStart/>`, `<w:commentRangeEnd/>`, and `<w:commentReference/>`
/// markers across multiple OOXML parts, returning `(updated_parts, total_comments_stripped)`.
pub fn strip_comments_in_parts(
    parts: &[(&str, &str)],
) -> Result<(Vec<(String, String)>, usize), ReviewError> {
    let mut updated_parts = Vec::new();
    let mut total_stripped = 0usize;

    for (part_name, xml) in parts {
        let (updated, stripped) = strip_comments_from_document_xml(xml)?;
        if stripped > 0 || updated != *xml {
            updated_parts.push(((*part_name).to_string(), updated));
            total_stripped += stripped;
        }
    }

    Ok((updated_parts, total_stripped))
}

struct MergeGroup {
    first_start: usize,
    last_end: usize,
    merged_starts: Vec<usize>,
}

#[derive(Debug, Clone, Copy)]
struct AppliedOp {
    span: ByteSpan,
    repl_len: usize,
}

#[derive(Debug, Clone)]
struct WorkingPara {
    orig_indices: Vec<usize>,
    span: ByteSpan,
    modified: bool,
}

#[derive(Debug, Clone)]
struct PostParaOrigin {
    orig_indices: Vec<usize>,
    modified: bool,
}

fn map_offset(off: usize, ops: &[AppliedOp], prefix_deltas: &[isize]) -> usize {
    let count = ops.partition_point(|op| op.span.end <= off);
    (off as isize + prefix_deltas[count]) as usize
}

fn build_working_paras(
    orig_idx: &DocumentIndex,
    merge_groups: &[MergeGroup],
    merge_ops: &[AppliedOp],
) -> Vec<WorkingPara> {
    if merge_ops.is_empty() || merge_groups.is_empty() {
        return orig_idx
            .paragraphs
            .iter()
            .map(|p| WorkingPara {
                orig_indices: vec![p.index],
                span: p.span,
                modified: false,
            })
            .collect();
    }

    let mut merged_into: HashMap<usize, usize> = HashMap::new();
    let mut group_end: HashMap<usize, usize> = HashMap::new();
    for g in merge_groups {
        group_end.insert(g.first_start, g.last_end);
        for &ms in &g.merged_starts {
            merged_into.insert(ms, g.first_start);
        }
    }

    let mut prefix_deltas = Vec::with_capacity(merge_ops.len() + 1);
    prefix_deltas.push(0isize);
    let mut running_delta = 0isize;
    for op in merge_ops {
        running_delta += op.repl_len as isize - op.span.len() as isize;
        prefix_deltas.push(running_delta);
    }

    let mut working_paras: Vec<WorkingPara> = Vec::with_capacity(orig_idx.paragraphs.len());
    let mut first_start_to_wp: HashMap<usize, usize> = HashMap::new();
    for p in &orig_idx.paragraphs {
        if merged_into.contains_key(&p.span.start) {
            continue;
        }
        let orig_end = group_end.get(&p.span.start).copied().unwrap_or(p.span.end);
        let is_merged_head = group_end.contains_key(&p.span.start);
        let wp_idx = working_paras.len();
        if is_merged_head {
            first_start_to_wp.insert(p.span.start, wp_idx);
        }
        working_paras.push(WorkingPara {
            orig_indices: vec![p.index],
            span: ByteSpan {
                start: map_offset(p.span.start, merge_ops, &prefix_deltas),
                end: map_offset(orig_end, merge_ops, &prefix_deltas),
            },
            modified: is_merged_head,
        });
    }

    for p in &orig_idx.paragraphs {
        if let Some(&first_start) = merged_into.get(&p.span.start)
            && let Some(&wp_idx) = first_start_to_wp.get(&first_start)
        {
            working_paras[wp_idx].orig_indices.push(p.index);
        }
    }

    working_paras
}

fn finalize_post_para_origins(
    working_paras: Vec<WorkingPara>,
    ops: &[AppliedOp],
) -> HashMap<usize, PostParaOrigin> {
    if ops.is_empty() {
        return working_paras
            .into_iter()
            .map(|wp| {
                (
                    wp.span.start,
                    PostParaOrigin {
                        orig_indices: wp.orig_indices,
                        modified: wp.modified,
                    },
                )
            })
            .collect();
    }

    let mut surviving: Vec<WorkingPara> = Vec::with_capacity(working_paras.len());
    for wp in working_paras {
        let idx = ops.partition_point(|op| op.span.start <= wp.span.start);
        let deleted = idx > 0 && ops[idx - 1].repl_len == 0 && ops[idx - 1].span.end >= wp.span.end;
        if !deleted {
            surviving.push(wp);
        }
    }

    let mut active: Vec<usize> = Vec::new();
    let mut next_wp = 0usize;
    for op in ops {
        while next_wp < surviving.len() && surviving[next_wp].span.start <= op.span.start {
            let wp_start = surviving[next_wp].span.start;
            while let Some(&top) = active.last() {
                if surviving[top].span.end <= wp_start {
                    active.pop();
                } else {
                    break;
                }
            }
            active.push(next_wp);
            next_wp += 1;
        }
        while let Some(&top) = active.last() {
            if surviving[top].span.end <= op.span.start {
                active.pop();
            } else {
                break;
            }
        }
        if let Some(&inner_idx) = active
            .iter()
            .rev()
            .find(|&&i| op.span.end <= surviving[i].span.end)
        {
            surviving[inner_idx].modified = true;
        }
    }

    let mut prefix_deltas = Vec::with_capacity(ops.len() + 1);
    prefix_deltas.push(0isize);
    let mut running_delta = 0isize;
    for op in ops {
        running_delta += op.repl_len as isize - op.span.len() as isize;
        prefix_deltas.push(running_delta);
    }

    let mut result = HashMap::with_capacity(surviving.len());
    for wp in surviving {
        let post_start = map_offset(wp.span.start, ops, &prefix_deltas);
        result.insert(
            post_start,
            PostParaOrigin {
                orig_indices: wp.orig_indices,
                modified: wp.modified,
            },
        );
    }
    result
}

fn count_double_spaces(text: &str) -> usize {
    text.as_bytes().windows(2).filter(|w| *w == b"  ").count()
}

fn count_space_before_punct(text: &str) -> usize {
    text.as_bytes()
        .windows(2)
        .filter(|w| matches!(*w, b" ." | b" ," | b" ;"))
        .count()
}

fn merge_deleted_para_breaks_for_accept(
    xml: &str,
    filter: Option<&RevisionFilter>,
) -> Result<(String, usize, Vec<MergeGroup>, Vec<AppliedOp>), ReviewError> {
    #[derive(Clone)]
    struct ParaInfo {
        span: ByteSpan,
        is_empty: bool,
        open_end: usize,
        close_start: usize,
        ppr_span: Option<ByteSpan>,
        ppr_close_start: Option<usize>,
        ppr_change_start: Option<usize>,
        ppr_has_sect_pr: bool,
        ppr_sect_pr_xml: Option<String>,
        rpr_in_ppr_span: Option<ByteSpan>,
        rpr_in_ppr_other_children: bool,
        matched_para_del: Option<ByteSpan>,
        unmatched_para_del_xml: Option<String>,
    }

    enum ContainerItem {
        Para(ParaInfo),
        Other,
    }

    struct ActivePara {
        start: usize,
        para_depth: usize,
        open_end: usize,
        ppr_depth: Option<usize>,
        ppr_start: Option<usize>,
        ppr_span: Option<ByteSpan>,
        ppr_close_start: Option<usize>,
        ppr_change_start: Option<usize>,
        ppr_has_sect_pr: bool,
        ppr_sect_pr_xml: Option<String>,
        sect_pr_depth: Option<usize>,
        sect_pr_start: Option<usize>,
        rpr_depth: Option<usize>,
        rpr_start: Option<usize>,
        rpr_span: Option<ByteSpan>,
        rpr_other_children: bool,
        matched_del: Option<ByteSpan>,
        unmatched_del_xml: Option<String>,
        del_depth: Option<usize>,
        del_start: Option<usize>,
        del_matched: bool,
    }

    struct ContainerFrame {
        container_depth: usize,
        items: Vec<ContainerItem>,
        active_para: Option<ActivePara>,
    }

    let is_container = |tag: &str| {
        matches!(
            tag,
            "w:body"
                | "w:tc"
                | "w:hdr"
                | "w:ftr"
                | "w:footnote"
                | "w:endnote"
                | "w:txbxContent"
                | "w:sdtContent"
        )
    };

    let matches_filter = |e: &quick_xml::events::BytesStart<'_>| -> bool {
        let (id, author, _) = extract_rev_attrs(e);
        match filter {
            None => true,
            Some(f) => f.matches(&id, &author),
        }
    };

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut prop_snapshot_depth = 0usize;
    let mut container_stack: Vec<ContainerFrame> = Vec::new();
    let mut completed_containers: Vec<Vec<ContainerItem>> = Vec::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                depth += 1;
                let qn = e.name();
                let tag = qn.as_ref();
                if tag == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if prop_snapshot_depth > 0 {
                    if PROP_CHANGE_TAGS.contains(&tag) {
                        prop_snapshot_depth += 1;
                    }
                    continue;
                }
                if PROP_CHANGE_TAGS.contains(&tag) {
                    if let Some(frame) = container_stack.last_mut()
                        && let Some(ref mut ap) = frame.active_para
                    {
                        if tag == "w:pPrChange"
                            && ap.ppr_depth.is_some_and(|ppr_d| depth == ppr_d + 1)
                            && ap.ppr_change_start.is_none()
                        {
                            ap.ppr_change_start = Some(ev_start);
                        } else if tag == "w:rPrChange"
                            && ap.rpr_depth.is_some_and(|rpr_d| depth == rpr_d + 1)
                        {
                            ap.rpr_other_children = true;
                        }
                    }
                    prop_snapshot_depth = 1;
                    continue;
                }

                if is_container(tag) {
                    container_stack.push(ContainerFrame {
                        container_depth: depth,
                        items: Vec::new(),
                        active_para: None,
                    });
                    continue;
                }

                if let Some(frame) = container_stack.last_mut() {
                    if depth == frame.container_depth + 1 {
                        if tag == "w:p" {
                            frame.active_para = Some(ActivePara {
                                start: ev_start,
                                para_depth: depth,
                                open_end: ev_end,
                                ppr_depth: None,
                                ppr_start: None,
                                ppr_span: None,
                                ppr_close_start: None,
                                ppr_change_start: None,
                                ppr_has_sect_pr: false,
                                ppr_sect_pr_xml: None,
                                sect_pr_depth: None,
                                sect_pr_start: None,
                                rpr_depth: None,
                                rpr_start: None,
                                rpr_span: None,
                                rpr_other_children: false,
                                matched_del: None,
                                unmatched_del_xml: None,
                                del_depth: None,
                                del_start: None,
                                del_matched: false,
                            });
                        } else {
                            frame.items.push(ContainerItem::Other);
                        }
                        continue;
                    }

                    if let Some(ref mut ap) = frame.active_para {
                        if ap.ppr_depth.is_none()
                            && ap.ppr_span.is_none()
                            && depth == ap.para_depth + 1
                            && tag == "w:pPr"
                        {
                            ap.ppr_depth = Some(depth);
                            ap.ppr_start = Some(ev_start);
                        } else if let Some(ppr_d) = ap.ppr_depth {
                            if depth == ppr_d + 1 {
                                if tag == "w:rPr" && ap.rpr_span.is_none() {
                                    ap.rpr_depth = Some(depth);
                                    ap.rpr_start = Some(ev_start);
                                } else if tag == "w:sectPr" {
                                    ap.ppr_has_sect_pr = true;
                                    ap.sect_pr_depth = Some(depth);
                                    ap.sect_pr_start = Some(ev_start);
                                }
                            } else if let Some(rpr_d) = ap.rpr_depth {
                                if depth == rpr_d + 1 {
                                    if tag == "w:del"
                                        && ap.matched_del.is_none()
                                        && ap.unmatched_del_xml.is_none()
                                    {
                                        ap.del_depth = Some(depth);
                                        ap.del_start = Some(ev_start);
                                        ap.del_matched = matches_filter(e);
                                        if !ap.del_matched {
                                            ap.rpr_other_children = true;
                                        }
                                    } else {
                                        ap.rpr_other_children = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || prop_snapshot_depth > 0 {
                    continue;
                }
                let qn = e.name();
                let tag = qn.as_ref();
                let empty_depth = depth + 1;
                if is_container(tag) {
                    continue;
                }
                if let Some(frame) = container_stack.last_mut() {
                    if empty_depth == frame.container_depth + 1 {
                        if tag == "w:p" {
                            frame.items.push(ContainerItem::Para(ParaInfo {
                                span: ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                is_empty: true,
                                open_end: ev_end,
                                close_start: ev_end,
                                ppr_span: None,
                                ppr_close_start: None,
                                ppr_change_start: None,
                                ppr_has_sect_pr: false,
                                ppr_sect_pr_xml: None,
                                rpr_in_ppr_span: None,
                                rpr_in_ppr_other_children: false,
                                matched_para_del: None,
                                unmatched_para_del_xml: None,
                            }));
                        } else {
                            frame.items.push(ContainerItem::Other);
                        }
                        continue;
                    }
                    if let Some(ref mut ap) = frame.active_para {
                        if ap.ppr_depth.is_none()
                            && ap.ppr_span.is_none()
                            && empty_depth == ap.para_depth + 1
                            && tag == "w:pPr"
                        {
                            ap.ppr_span = Some(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                        } else if let Some(ppr_d) = ap.ppr_depth {
                            if empty_depth == ppr_d + 1 && tag == "w:sectPr" {
                                ap.ppr_has_sect_pr = true;
                                ap.ppr_sect_pr_xml = Some(xml[ev_start..ev_end].to_string());
                            } else if empty_depth == ppr_d + 1 && tag == "w:pPrChange" {
                                if ap.ppr_change_start.is_none() {
                                    ap.ppr_change_start = Some(ev_start);
                                }
                            } else if let Some(rpr_d) = ap.rpr_depth {
                                if empty_depth == rpr_d + 1 {
                                    if tag == "w:del"
                                        && ap.matched_del.is_none()
                                        && ap.unmatched_del_xml.is_none()
                                    {
                                        if matches_filter(e) {
                                            ap.matched_del = Some(ByteSpan {
                                                start: ev_start,
                                                end: ev_end,
                                            });
                                        } else {
                                            ap.rpr_other_children = true;
                                            ap.unmatched_del_xml =
                                                Some(xml[ev_start..ev_end].to_string());
                                        }
                                    } else {
                                        ap.rpr_other_children = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Event::End(ref e) => {
                let closing_depth = depth;
                depth = depth.saturating_sub(1);
                let qn = e.name();
                let tag = qn.as_ref();
                if tag == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if prop_snapshot_depth > 0 {
                    if PROP_CHANGE_TAGS.contains(&tag) {
                        prop_snapshot_depth -= 1;
                    }
                    continue;
                }

                if let Some(frame) = container_stack.last_mut() {
                    if frame.container_depth == closing_depth && is_container(tag) {
                        if let Some(done) = container_stack.pop() {
                            completed_containers.push(done.items);
                        }
                        continue;
                    }
                    if let Some(ref mut ap) = frame.active_para {
                        if ap.del_depth == Some(closing_depth) && tag == "w:del" {
                            ap.del_depth = None;
                            if let Some(ds) = ap.del_start.take() {
                                if ap.del_matched {
                                    ap.matched_del = Some(ByteSpan {
                                        start: ds,
                                        end: ev_end,
                                    });
                                } else {
                                    ap.unmatched_del_xml = Some(xml[ds..ev_end].to_string());
                                }
                            }
                            continue;
                        }
                        if ap.rpr_depth == Some(closing_depth) && tag == "w:rPr" {
                            ap.rpr_depth = None;
                            if let Some(rs) = ap.rpr_start.take() {
                                ap.rpr_span = Some(ByteSpan {
                                    start: rs,
                                    end: ev_end,
                                });
                            }
                            continue;
                        }
                        if ap.sect_pr_depth == Some(closing_depth) && tag == "w:sectPr" {
                            ap.sect_pr_depth = None;
                            if let Some(ss) = ap.sect_pr_start.take() {
                                ap.ppr_sect_pr_xml = Some(xml[ss..ev_end].to_string());
                            }
                            continue;
                        }
                        if ap.ppr_depth == Some(closing_depth) && tag == "w:pPr" {
                            ap.ppr_depth = None;
                            ap.ppr_close_start = Some(ev_start);
                            if let Some(ps) = ap.ppr_start.take() {
                                ap.ppr_span = Some(ByteSpan {
                                    start: ps,
                                    end: ev_end,
                                });
                            }
                            continue;
                        }
                        if ap.para_depth == closing_depth && tag == "w:p" {
                            if let Some(done_p) = frame.active_para.take() {
                                frame.items.push(ContainerItem::Para(ParaInfo {
                                    span: ByteSpan {
                                        start: done_p.start,
                                        end: ev_end,
                                    },
                                    is_empty: false,
                                    open_end: done_p.open_end,
                                    close_start: ev_start,
                                    ppr_span: done_p.ppr_span,
                                    ppr_close_start: done_p.ppr_close_start,
                                    ppr_change_start: done_p.ppr_change_start,
                                    ppr_has_sect_pr: done_p.ppr_has_sect_pr,
                                    ppr_sect_pr_xml: done_p.ppr_sect_pr_xml,
                                    rpr_in_ppr_span: done_p.rpr_span,
                                    rpr_in_ppr_other_children: done_p.rpr_other_children,
                                    matched_para_del: done_p.matched_del,
                                    unmatched_para_del_xml: done_p.unmatched_del_xml,
                                }));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let mut patches = PatchSet::new();
    let mut ops: Vec<AppliedOp> = Vec::new();
    let mut merge_groups: Vec<MergeGroup> = Vec::new();
    let mut merged_count = 0usize;

    for items in completed_containers {
        let mut idx = 0usize;
        while idx < items.len() {
            let Some(first) = (match &items[idx] {
                ContainerItem::Para(p) if p.matched_para_del.is_some() => Some(p),
                _ => None,
            }) else {
                idx += 1;
                continue;
            };
            let mut end_idx = idx;
            while end_idx + 1 < items.len() {
                match &items[end_idx + 1] {
                    ContainerItem::Para(next_p) => {
                        end_idx += 1;
                        if next_p.matched_para_del.is_none() {
                            break;
                        }
                    }
                    ContainerItem::Other => break,
                }
            }
            if end_idx == idx {
                // No immediately following sibling <w:p> to merge; leave <w:del/> for normal cleanup.
                idx += 1;
                continue;
            }

            let Some(del_span) = (if !first.rpr_in_ppr_other_children {
                first.rpr_in_ppr_span.or(first.matched_para_del)
            } else {
                first.matched_para_del
            }) else {
                idx += 1;
                continue;
            };

            let unmatched_del = if let ContainerItem::Para(last_p) = &items[end_idx] {
                last_p.unmatched_para_del_xml.as_deref()
            } else {
                None
            };
            let rpr_repl = match unmatched_del {
                Some(unmatched) if !first.rpr_in_ppr_other_children => {
                    format!("<w:rPr>{unmatched}</w:rPr>")
                }
                Some(unmatched) => unmatched.to_string(),
                None => String::new(),
            };

            let carried_sect: Option<&str> = if !first.ppr_has_sect_pr {
                let mut found: Option<&str> = None;
                for item in &items[idx + 1..=end_idx] {
                    if let ContainerItem::Para(p) = item
                        && let Some(ref sxml) = p.ppr_sect_pr_xml
                    {
                        found = Some(sxml.as_str());
                    }
                }
                found
            } else {
                None
            };

            let sect_insert_pos = first.ppr_change_start.or(first.ppr_close_start);
            match (carried_sect, sect_insert_pos) {
                (Some(sxml), Some(ins_pos)) if del_span.end == ins_pos => {
                    let mut combined = rpr_repl;
                    combined.push_str(sxml);
                    ops.push(AppliedOp {
                        span: del_span,
                        repl_len: combined.len(),
                    });
                    patches.replace(del_span, combined);
                }
                (Some(sxml), Some(ins_pos)) => {
                    ops.push(AppliedOp {
                        span: del_span,
                        repl_len: rpr_repl.len(),
                    });
                    if rpr_repl.is_empty() {
                        patches.delete(del_span);
                    } else {
                        patches.replace(del_span, rpr_repl);
                    }
                    ops.push(AppliedOp {
                        span: ByteSpan {
                            start: ins_pos,
                            end: ins_pos,
                        },
                        repl_len: sxml.len(),
                    });
                    patches.insert_at(ins_pos, sxml);
                }
                _ => {
                    ops.push(AppliedOp {
                        span: del_span,
                        repl_len: rpr_repl.len(),
                    });
                    if rpr_repl.is_empty() {
                        patches.delete(del_span);
                    } else {
                        patches.replace(del_span, rpr_repl);
                    }
                }
            }

            let mut merged_starts = Vec::with_capacity(end_idx - idx);
            let mut last_end = first.span.end;
            for k in idx + 1..=end_idx {
                let ContainerItem::Para(prev) = &items[k - 1] else {
                    unreachable!();
                };
                let ContainerItem::Para(curr) = &items[k] else {
                    unreachable!();
                };
                merged_starts.push(curr.span.start);
                last_end = curr.span.end;
                if curr.is_empty {
                    if k == end_idx {
                        let sp = ByteSpan {
                            start: prev.close_start,
                            end: curr.span.end,
                        };
                        let repl = "</w:p>".to_string();
                        ops.push(AppliedOp {
                            span: sp,
                            repl_len: repl.len(),
                        });
                        patches.replace(sp, repl);
                    } else {
                        let sp = ByteSpan {
                            start: prev.close_start,
                            end: curr.span.end,
                        };
                        patches.delete(sp);
                        ops.push(AppliedOp {
                            span: sp,
                            repl_len: 0,
                        });
                    }
                } else {
                    let curr_content_start = curr.ppr_span.map_or(curr.open_end, |sp| sp.end);
                    let sp = ByteSpan {
                        start: prev.close_start,
                        end: curr_content_start,
                    };
                    patches.delete(sp);
                    ops.push(AppliedOp {
                        span: sp,
                        repl_len: 0,
                    });
                }
                merged_count += 1;
            }
            merge_groups.push(MergeGroup {
                first_start: first.span.start,
                last_end,
                merged_starts,
            });

            idx = end_idx + 1;
        }
    }

    if patches.is_empty() {
        return Ok((xml.to_string(), 0, Vec::new(), Vec::new()));
    }
    let updated = patches.apply(xml)?;
    ops.sort_by_key(|op| (op.span.start, op.span.end));
    Ok((updated, merged_count, merge_groups, ops))
}

/// Accepts all Track Changes (`<w:ins>`, `<w:del>`, property change tags) in
/// `word/document.xml` using surgical byte-span patches while preserving all
/// namespaces, citations, equations, and media, and diagnosing orphan math or spacing hazards.
pub fn accept_all_revisions(
    doc_xml: &str,
    index: &DocumentIndex,
) -> Result<(String, AcceptReport), ReviewError> {
    accept_revisions_impl(doc_xml, index, None)
}

/// Accepts matching Track Changes (`<w:ins>`, `<w:del>`, property change tags) in
/// `word/document.xml` filtered by `RevisionFilter`. An empty filter matches all revisions.
pub fn accept_revisions(
    doc_xml: &str,
    index: &DocumentIndex,
    filter: &RevisionFilter,
) -> Result<(String, AcceptReport), ReviewError> {
    if filter.is_empty() {
        accept_revisions_impl(doc_xml, index, None)
    } else {
        accept_revisions_impl(doc_xml, index, Some(filter))
    }
}

struct TrFrame {
    is_cell: bool,
    start: usize,
    tr_depth: usize,
    tr_pr_depth: Option<usize>,
    tr_pr_span_start: Option<usize>,
    tr_pr_has_other_children: bool,
    pending_tr_tag: Option<(usize, usize, bool, bool)>,
    matched_del: bool,
    matched_ins: bool,
    matched_tags: Vec<ByteSpan>,
}

impl TrFrame {
    fn new(is_cell: bool, start: usize, tr_depth: usize) -> Self {
        Self {
            is_cell,
            start,
            tr_depth,
            tr_pr_depth: None,
            tr_pr_span_start: None,
            tr_pr_has_other_children: false,
            pending_tr_tag: None,
            matched_del: false,
            matched_ins: false,
            matched_tags: Vec::new(),
        }
    }

    fn pr_tag(&self) -> &'static str {
        if self.is_cell { "w:tcPr" } else { "w:trPr" }
    }

    fn ins_tag(&self) -> &'static str {
        if self.is_cell { "w:cellIns" } else { "w:ins" }
    }

    fn del_tag(&self) -> &'static str {
        if self.is_cell { "w:cellDel" } else { "w:del" }
    }
}

enum TrStartOutcome {
    Consumed {
        entered_pr_tag: Option<&'static str>,
    },
    Continue,
}

#[inline]
fn matches_rev_filter(
    e: &quick_xml::events::BytesStart<'_>,
    filter: Option<&RevisionFilter>,
) -> (bool, String) {
    let (id, author, _) = extract_rev_attrs(e);
    let matched = match filter {
        None => true,
        Some(f) => f.matches(&id, &author),
    };
    (matched, id)
}

#[inline]
fn rev_ancestor_deleting(stack: &[RevFrame], is_accept: bool) -> bool {
    if is_accept {
        stack.iter().any(|f| {
            f.matched
                && matches!(
                    f.kind,
                    RevKind::Del | RevKind::MoveFrom | RevKind::PropChange
                )
        })
    } else {
        stack
            .iter()
            .any(|f| f.matched && matches!(f.kind, RevKind::Ins | RevKind::MoveTo))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MoveRangeKind {
    FromStart,
    FromEnd,
    ToStart,
    ToEnd,
}

impl MoveRangeKind {
    fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "w:moveFromRangeStart" => Some(Self::FromStart),
            "w:moveFromRangeEnd" => Some(Self::FromEnd),
            "w:moveToRangeStart" => Some(Self::ToStart),
            "w:moveToRangeEnd" => Some(Self::ToEnd),
            _ => None,
        }
    }
}

fn match_move_range_tag(
    kind: MoveRangeKind,
    e: &quick_xml::events::BytesStart<'_>,
    filter: Option<&RevisionFilter>,
    matched_from_ids: &mut HashSet<String>,
    matched_to_ids: &mut HashSet<String>,
) -> bool {
    match kind {
        MoveRangeKind::FromStart => {
            let (m, id) = matches_rev_filter(e, filter);
            if m && !id.is_empty() {
                matched_from_ids.insert(id);
            }
            m
        }
        MoveRangeKind::FromEnd => {
            let (id, _, _) = extract_rev_attrs(e);
            filter.is_none()
                || matched_from_ids.contains(&id)
                || filter.is_some_and(|f| !f.ids.is_empty() && f.matches(&id, ""))
        }
        MoveRangeKind::ToStart => {
            let (m, id) = matches_rev_filter(e, filter);
            if m && !id.is_empty() {
                matched_to_ids.insert(id);
            }
            m
        }
        MoveRangeKind::ToEnd => {
            let (id, _, _) = extract_rev_attrs(e);
            filter.is_none()
                || matched_to_ids.contains(&id)
                || filter.is_some_and(|f| !f.ids.is_empty() && f.matches(&id, ""))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_rev_start_tr_and_guards(
    qn: &str,
    e: &quick_xml::events::BytesStart<'_>,
    ev_start: usize,
    depth: usize,
    fallback_depth: &mut usize,
    prop_snapshot_depth: &mut usize,
    tr_stack: &mut Vec<TrFrame>,
    rev_stack: &[RevFrame],
    filter: Option<&RevisionFilter>,
    is_accept: bool,
) -> TrStartOutcome {
    if qn == "mc:Fallback" {
        *fallback_depth += 1;
        return TrStartOutcome::Consumed {
            entered_pr_tag: None,
        };
    }
    if *fallback_depth > 0 {
        return TrStartOutcome::Consumed {
            entered_pr_tag: None,
        };
    }
    if *prop_snapshot_depth > 0 {
        if PROP_CHANGE_TAGS.contains(&qn) {
            *prop_snapshot_depth += 1;
        }
        return TrStartOutcome::Consumed {
            entered_pr_tag: None,
        };
    }
    if qn == "w:tr" {
        tr_stack.push(TrFrame::new(false, ev_start, depth));
        return TrStartOutcome::Consumed {
            entered_pr_tag: None,
        };
    }
    if qn == "w:tc" {
        tr_stack.push(TrFrame::new(true, ev_start, depth));
        return TrStartOutcome::Consumed {
            entered_pr_tag: None,
        };
    }
    if let Some(tr) = tr_stack.last_mut() {
        let pr_tag = tr.pr_tag();
        let ins_tag = tr.ins_tag();
        let del_tag = tr.del_tag();
        if tr.tr_pr_depth.is_none() && depth == tr.tr_depth + 1 && qn == pr_tag {
            tr.tr_pr_depth = Some(depth);
            tr.tr_pr_span_start = Some(ev_start);
            return TrStartOutcome::Consumed {
                entered_pr_tag: Some(pr_tag),
            };
        }
        if let Some(pr_d) = tr.tr_pr_depth {
            if depth == pr_d + 1 && (qn == ins_tag || qn == del_tag) {
                let (m, _) = matches_rev_filter(e, filter);
                let matched = !rev_ancestor_deleting(rev_stack, is_accept) && m;
                tr.pending_tr_tag = Some((ev_start, depth, qn == ins_tag, matched));
                return TrStartOutcome::Consumed {
                    entered_pr_tag: None,
                };
            } else if depth == pr_d + 1 && !PROP_CHANGE_TAGS.contains(&qn) {
                tr.tr_pr_has_other_children = true;
            }
        }
    }
    TrStartOutcome::Continue
}

fn outermost_spans(mut spans: Vec<ByteSpan>) -> Vec<ByteSpan> {
    spans.sort_by_key(|sp| (sp.start, std::cmp::Reverse(sp.end)));
    let mut kept: Vec<ByteSpan> = Vec::new();
    for sp in spans {
        if kept
            .iter()
            .any(|outer| sp.start >= outer.start && sp.end <= outer.end)
        {
            continue;
        }
        kept.push(sp);
    }
    kept
}

fn accept_revisions_impl(
    doc_xml: &str,
    index: &DocumentIndex,
    filter: Option<&RevisionFilter>,
) -> Result<(String, AcceptReport), ReviewError> {
    let (merged_doc_cow, para_breaks_merged, merge_groups, merge_ops) =
        merge_deleted_para_breaks_for_accept(doc_xml, filter)?;
    let working_xml = merged_doc_cow.as_str();

    let mut reader = Reader::from_str(working_xml);
    reader.config_mut().trim_text(false);

    let mut pending_deletes: Vec<ByteSpan> = Vec::new();
    let mut deleted_tr_spans: Vec<ByteSpan> = Vec::new();
    let mut tr_stack: Vec<TrFrame> = Vec::new();
    let mut depth = 0usize;
    let mut ins_unwrapped = 0usize;
    let mut del_removed = para_breaks_merged;
    let mut prop_changes_removed = 0usize;

    let mut fallback_depth = 0usize;
    let mut prop_snapshot_depth = 0usize;
    let mut rev_stack: Vec<RevFrame> = Vec::new();
    let mut move_range_stack: Vec<(MoveRangeKind, usize, usize, bool)> = Vec::new();
    let mut matched_from_ids: HashSet<String> = HashSet::new();
    let mut matched_to_ids: HashSet<String> = HashSet::new();

    let matches_filter =
        |e: &quick_xml::events::BytesStart<'_>| -> (bool, String) { matches_rev_filter(e, filter) };

    let ancestor_deleting = |stack: &[RevFrame]| -> bool { rev_ancestor_deleting(stack, true) };

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                depth += 1;
                let qn = e.name();
                if matches!(
                    handle_rev_start_tr_and_guards(
                        qn.as_ref(),
                        e,
                        ev_start,
                        depth,
                        &mut fallback_depth,
                        &mut prop_snapshot_depth,
                        &mut tr_stack,
                        &rev_stack,
                        filter,
                        true,
                    ),
                    TrStartOutcome::Consumed { .. }
                ) {
                    continue;
                }

                if PROP_CHANGE_TAGS.contains(&qn.as_ref()) {
                    let anc_del = ancestor_deleting(&rev_stack);
                    let (m, id) = matches_filter(e);
                    if !(!anc_del && m) {
                        if let Some(tr) = tr_stack.last_mut() {
                            if tr.tr_pr_depth.is_some_and(|d| depth == d + 1) {
                                tr.tr_pr_has_other_children = true;
                            }
                        }
                    }
                    rev_stack.push(RevFrame {
                        kind: RevKind::PropChange,
                        open_span: ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        matched: !anc_del && m,
                        ancestor_deleting: anc_del,
                        id,
                    });
                    prop_snapshot_depth = 1;
                    continue;
                }

                if matches!(qn.as_ref(), "w:del" | "w:ins" | "w:moveFrom" | "w:moveTo") {
                    let kind = match qn.as_ref() {
                        "w:del" => RevKind::Del,
                        "w:ins" => RevKind::Ins,
                        "w:moveFrom" => RevKind::MoveFrom,
                        _ => RevKind::MoveTo,
                    };
                    let anc_del = ancestor_deleting(&rev_stack);
                    let (m, id) = matches_filter(e);
                    rev_stack.push(RevFrame {
                        kind,
                        open_span: ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        matched: !anc_del && m,
                        ancestor_deleting: anc_del,
                        id,
                    });
                } else if let Some(kind) = MoveRangeKind::from_tag(qn.as_ref()) {
                    let anc_del = ancestor_deleting(&rev_stack);
                    let m = match_move_range_tag(
                        kind,
                        e,
                        filter,
                        &mut matched_from_ids,
                        &mut matched_to_ids,
                    );
                    move_range_stack.push((kind, ev_start, depth, m && !anc_del));
                }
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if fallback_depth > 0 || prop_snapshot_depth > 0 || ancestor_deleting(&rev_stack) {
                    continue;
                }
                let empty_depth = depth + 1;
                if let Some(tr) = tr_stack.last_mut() {
                    if tr.tr_pr_depth.is_some_and(|d| empty_depth == d + 1) {
                        let ins_tag = tr.ins_tag();
                        let del_tag = tr.del_tag();
                        if qn.as_ref() == ins_tag {
                            let (m, _) = matches_filter(e);
                            if m {
                                tr.matched_ins = true;
                                tr.matched_tags.push(ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                });
                                ins_unwrapped += 1;
                            } else {
                                tr.tr_pr_has_other_children = true;
                            }
                            continue;
                        } else if qn.as_ref() == del_tag {
                            let (m, _) = matches_filter(e);
                            if m {
                                tr.matched_del = true;
                                del_removed += 1;
                            } else {
                                tr.tr_pr_has_other_children = true;
                            }
                            continue;
                        } else if PROP_CHANGE_TAGS.contains(&qn.as_ref()) {
                            let (m, _) = matches_filter(e);
                            if !m {
                                tr.tr_pr_has_other_children = true;
                            }
                        } else {
                            tr.tr_pr_has_other_children = true;
                        }
                    }
                }

                if matches!(qn.as_ref(), "w:ins" | "w:del" | "w:moveFrom" | "w:moveTo") {
                    let (m, _) = matches_filter(e);
                    if m {
                        pending_deletes.push(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                        if matches!(qn.as_ref(), "w:del" | "w:moveFrom") {
                            del_removed += 1;
                        }
                    }
                } else if let Some(kind) = MoveRangeKind::from_tag(qn.as_ref()) {
                    if match_move_range_tag(
                        kind,
                        e,
                        filter,
                        &mut matched_from_ids,
                        &mut matched_to_ids,
                    ) {
                        pending_deletes.push(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    }
                } else if PROP_CHANGE_TAGS.contains(&qn.as_ref()) {
                    let (m, _) = matches_filter(e);
                    if m {
                        pending_deletes.push(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                        prop_changes_removed += 1;
                    }
                }
            }
            Event::End(ref e) => {
                let closing_depth = depth;
                depth = depth.saturating_sub(1);
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if prop_snapshot_depth > 0 {
                    if PROP_CHANGE_TAGS.contains(&qn.as_ref()) {
                        prop_snapshot_depth -= 1;
                        if prop_snapshot_depth == 0 {
                            if let Some(pos) = rev_stack
                                .iter()
                                .rposition(|f| f.kind == RevKind::PropChange)
                            {
                                let frame = rev_stack.remove(pos);
                                if frame.matched && !frame.ancestor_deleting {
                                    pending_deletes.push(ByteSpan {
                                        start: frame.open_span.start,
                                        end: ev_end,
                                    });
                                    prop_changes_removed += 1;
                                }
                            }
                        }
                    }
                    continue;
                }

                if let Some(tr) = tr_stack.last_mut() {
                    let ins_tag = tr.ins_tag();
                    let del_tag = tr.del_tag();
                    let pr_tag = tr.pr_tag();
                    let elem_tag = if tr.is_cell { "w:tc" } else { "w:tr" };
                    if let Some((tag_s, tag_d, is_ins, matched)) = tr.pending_tr_tag {
                        if closing_depth == tag_d
                            && (qn.as_ref() == ins_tag || qn.as_ref() == del_tag)
                        {
                            tr.pending_tr_tag = None;
                            if matched {
                                if is_ins {
                                    tr.matched_ins = true;
                                    tr.matched_tags.push(ByteSpan {
                                        start: tag_s,
                                        end: ev_end,
                                    });
                                    ins_unwrapped += 1;
                                } else {
                                    tr.matched_del = true;
                                    del_removed += 1;
                                }
                            } else {
                                tr.tr_pr_has_other_children = true;
                            }
                            continue;
                        }
                    }
                    if tr.tr_pr_depth == Some(closing_depth) && qn.as_ref() == pr_tag {
                        tr.tr_pr_depth = None;
                        if !tr.matched_del && !tr.matched_tags.is_empty() {
                            if !tr.tr_pr_has_other_children {
                                if let Some(pr_s) = tr.tr_pr_span_start {
                                    pending_deletes.push(ByteSpan {
                                        start: pr_s,
                                        end: ev_end,
                                    });
                                }
                            } else {
                                pending_deletes.extend(tr.matched_tags.iter().copied());
                            }
                        }
                        continue;
                    }
                    if tr.tr_depth == closing_depth && qn.as_ref() == elem_tag {
                        if let Some(done_tr) = tr_stack.pop()
                            && done_tr.matched_del
                        {
                            deleted_tr_spans.push(ByteSpan {
                                start: done_tr.start,
                                end: ev_end,
                            });
                        }
                        continue;
                    }
                }

                if matches!(qn.as_ref(), "w:del" | "w:moveFrom") {
                    let target_kind = if qn.as_ref() == "w:del" {
                        RevKind::Del
                    } else {
                        RevKind::MoveFrom
                    };
                    if let Some(pos) = rev_stack.iter().rposition(|f| f.kind == target_kind) {
                        let frame = rev_stack.remove(pos);
                        if frame.matched && !frame.ancestor_deleting {
                            pending_deletes.push(ByteSpan {
                                start: frame.open_span.start,
                                end: ev_end,
                            });
                            del_removed += 1;
                        }
                    }
                } else if matches!(qn.as_ref(), "w:ins" | "w:moveTo") {
                    let target_kind = if qn.as_ref() == "w:ins" {
                        RevKind::Ins
                    } else {
                        RevKind::MoveTo
                    };
                    if let Some(pos) = rev_stack.iter().rposition(|f| f.kind == target_kind) {
                        let frame = rev_stack.remove(pos);
                        if frame.matched && !frame.ancestor_deleting {
                            pending_deletes.push(frame.open_span);
                            pending_deletes.push(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                            ins_unwrapped += 1;
                        }
                    }
                } else if let Some(kind) = MoveRangeKind::from_tag(qn.as_ref()) {
                    if let Some(pos) = move_range_stack
                        .iter()
                        .rposition(|(k, _, d, _)| *k == kind && *d == closing_depth)
                    {
                        let (_, start, _, should_delete) = move_range_stack.remove(pos);
                        if should_delete {
                            pending_deletes.push(ByteSpan { start, end: ev_end });
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let outer_trs = outermost_spans(deleted_tr_spans);
    let outer_deletes = outermost_spans(pending_deletes);
    let mut patches = PatchSet::new();
    let mut applied_ops: Vec<AppliedOp> = Vec::new();
    for sp in &outer_trs {
        patches.delete(*sp);
        applied_ops.push(AppliedOp {
            span: *sp,
            repl_len: 0,
        });
    }
    for sp in outer_deletes {
        if outer_trs
            .iter()
            .any(|outer| sp.start >= outer.start && sp.end <= outer.end)
        {
            continue;
        }
        patches.delete(sp);
        applied_ops.push(AppliedOp {
            span: sp,
            repl_len: 0,
        });
    }

    let had_mutations = !patches.is_empty() || para_breaks_merged > 0;
    let updated = patches.apply(working_xml)?;
    let post_para_origins = if had_mutations {
        applied_ops.sort_by_key(|op| (op.span.start, op.span.end));
        let working_paras = build_working_paras(index, &merge_groups, &merge_ops);
        finalize_post_para_origins(working_paras, &applied_ops)
    } else {
        HashMap::new()
    };
    let hazards = audit_post_revision_hazards(
        doc_xml,
        index,
        &updated,
        had_mutations,
        false,
        &post_para_origins,
    )?;

    Ok((
        updated,
        AcceptReport {
            ins_unwrapped,
            del_removed,
            prop_changes_removed,
            comments_stripped: 0,
            para_breaks_merged,
            parts_updated: Vec::new(),
            hazards,
        },
    ))
}

/// Rejects all Track Changes (`<w:ins>`, `<w:del>`, `<w:moveFrom>`, `<w:moveTo>`, move range
/// markers, `*PrChange`, and `<w:tblGridChange>`) in `word/document.xml`, restoring original
/// content and property snapshots while guarding protected math and citations.
pub fn reject_all_revisions(
    doc_xml: &str,
    index: &DocumentIndex,
) -> Result<(String, RejectReport), ReviewError> {
    reject_revisions(doc_xml, index, &RevisionFilter::default(), true)
}

/// Rejects matching Track Changes in `word/document.xml` using surgical byte-span patches:
/// removes matching `<w:ins>` / `<w:moveTo>` blocks (refusing if they directly enclose `<m:oMath>` or
/// protected field/citation markup), unwraps matching `<w:del>` / `<w:moveFrom>` / `<w:delText>` back to `<w:t>`,
/// removes paired move range markers, and restores matching property/grid change (`*PrChange`, `tblGridChange`) snapshots via a `RevFrame` stack.
pub fn reject_revisions(
    doc_xml: &str,
    index: &DocumentIndex,
    filter: &RevisionFilter,
    reject_all: bool,
) -> Result<(String, RejectReport), ReviewError> {
    if !reject_all && filter.is_empty() {
        return Err(ReviewError::Edit(
            "must specify revision ids, author, or reject_all=true".to_string(),
        ));
    }

    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    let mut pending_ops: Vec<(ByteSpan, String)> = Vec::new();
    let mut pr_replacements: Vec<(ByteSpan, String)> = Vec::new();
    let mut deleted_tr_spans: Vec<ByteSpan> = Vec::new();
    let mut tr_stack: Vec<TrFrame> = Vec::new();
    let mut depth = 0usize;
    let mut ins_removed = 0usize;
    let mut del_restored = 0usize;
    let mut prop_changes_removed = 0usize;

    let mut fallback_depth = 0usize;
    let mut prop_snapshot_depth = 0usize;
    let mut rev_stack: Vec<RevFrame> = Vec::new();
    let mut move_range_stack: Vec<(MoveRangeKind, usize, usize, bool)> = Vec::new();
    let mut pr_stack: Vec<(usize, &'static str)> = Vec::new();
    let mut matched_from_ids: HashSet<String> = HashSet::new();
    let mut matched_to_ids: HashSet<String> = HashSet::new();

    let eff_filter = if reject_all { None } else { Some(filter) };
    let matches_target = |e: &quick_xml::events::BytesStart<'_>| -> (bool, String) {
        matches_rev_filter(e, eff_filter)
    };

    let ancestor_deleting = |stack: &[RevFrame]| -> bool { rev_ancestor_deleting(stack, false) };

    let should_revert_del_text = |stack: &[RevFrame]| -> bool {
        !rev_ancestor_deleting(stack, false)
            && !stack
                .iter()
                .any(|f| !f.matched && matches!(f.kind, RevKind::Del | RevKind::MoveFrom))
            && stack
                .iter()
                .any(|f| f.matched && matches!(f.kind, RevKind::Del | RevKind::MoveFrom))
    };

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                depth += 1;
                let qn = e.name();
                if let TrStartOutcome::Consumed { entered_pr_tag } = handle_rev_start_tr_and_guards(
                    qn.as_ref(),
                    e,
                    ev_start,
                    depth,
                    &mut fallback_depth,
                    &mut prop_snapshot_depth,
                    &mut tr_stack,
                    &rev_stack,
                    eff_filter,
                    false,
                ) {
                    if let Some(pr_tag) = entered_pr_tag {
                        // Also push onto pr_stack so w:trPrChange / w:tcPrChange rollback works seamlessly.
                        pr_stack.push((ev_start, pr_tag));
                    }
                    continue;
                }

                if PROP_CHANGE_TAGS.contains(&qn.as_ref()) {
                    let anc_del = ancestor_deleting(&rev_stack);
                    let (m, id) = matches_target(e);
                    if !(!anc_del && m) {
                        if let Some(tr) = tr_stack.last_mut() {
                            if tr.tr_pr_depth.is_some_and(|d| depth == d + 1) {
                                tr.tr_pr_has_other_children = true;
                            }
                        }
                    }
                    rev_stack.push(RevFrame {
                        kind: RevKind::PropChange,
                        open_span: ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        matched: !anc_del && m,
                        ancestor_deleting: anc_del,
                        id,
                    });
                    prop_snapshot_depth = 1;
                    continue;
                }

                if let Some(pr_tag) = pr_tag_name(qn.as_ref()) {
                    pr_stack.push((ev_start, pr_tag));
                    continue;
                }

                if matches!(qn.as_ref(), "w:ins" | "w:del" | "w:moveFrom" | "w:moveTo") {
                    let kind = match qn.as_ref() {
                        "w:ins" => RevKind::Ins,
                        "w:del" => RevKind::Del,
                        "w:moveFrom" => RevKind::MoveFrom,
                        _ => RevKind::MoveTo,
                    };
                    let anc_del = ancestor_deleting(&rev_stack);
                    let (m, id) = matches_target(e);
                    rev_stack.push(RevFrame {
                        kind,
                        open_span: ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        matched: !anc_del && m,
                        ancestor_deleting: anc_del,
                        id,
                    });
                    continue;
                }

                if let Some(kind) = MoveRangeKind::from_tag(qn.as_ref()) {
                    let anc_del = ancestor_deleting(&rev_stack);
                    let m = match_move_range_tag(
                        kind,
                        e,
                        eff_filter,
                        &mut matched_from_ids,
                        &mut matched_to_ids,
                    );
                    move_range_stack.push((kind, ev_start, depth, m && !anc_del));
                    continue;
                }

                if should_revert_del_text(&rev_stack) {
                    if qn.as_ref() == "w:delText" {
                        pending_ops.push((
                            ByteSpan {
                                start: ev_start,
                                end: ev_start + "<w:delText".len(),
                            },
                            "<w:t".to_string(),
                        ));
                    } else if qn.as_ref() == "w:delInstrText" {
                        pending_ops.push((
                            ByteSpan {
                                start: ev_start,
                                end: ev_start + "<w:delInstrText".len(),
                            },
                            "<w:instrText".to_string(),
                        ));
                    }
                }
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if fallback_depth > 0 || prop_snapshot_depth > 0 || ancestor_deleting(&rev_stack) {
                    continue;
                }
                let empty_depth = depth + 1;
                if let Some(tr) = tr_stack.last_mut() {
                    if tr.tr_pr_depth.is_some_and(|d| empty_depth == d + 1) {
                        let ins_tag = tr.ins_tag();
                        let del_tag = tr.del_tag();
                        if qn.as_ref() == ins_tag {
                            let (matched, _) = matches_target(e);
                            if matched {
                                tr.matched_ins = true;
                                ins_removed += 1;
                            } else {
                                tr.tr_pr_has_other_children = true;
                            }
                            continue;
                        } else if qn.as_ref() == del_tag {
                            let (matched, _) = matches_target(e);
                            if matched {
                                tr.matched_del = true;
                                tr.matched_tags.push(ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                });
                                del_restored += 1;
                            } else {
                                tr.tr_pr_has_other_children = true;
                            }
                            continue;
                        } else if PROP_CHANGE_TAGS.contains(&qn.as_ref()) {
                            let (matched, _) = matches_target(e);
                            if !matched {
                                tr.tr_pr_has_other_children = true;
                            }
                        } else {
                            tr.tr_pr_has_other_children = true;
                        }
                    }
                }
                match qn.as_ref() {
                    "w:ins" | "w:moveTo" => {
                        let (matched, _) = matches_target(e);
                        if matched {
                            pending_ops.push((
                                ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                String::new(),
                            ));
                            ins_removed += 1;
                        }
                    }
                    "w:del" | "w:moveFrom" => {
                        let (matched, _) = matches_target(e);
                        if matched {
                            pending_ops.push((
                                ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                String::new(),
                            ));
                            del_restored += 1;
                        }
                    }
                    t if MoveRangeKind::from_tag(t).is_some() => {
                        if let Some(kind) = MoveRangeKind::from_tag(t)
                            && match_move_range_tag(
                                kind,
                                e,
                                eff_filter,
                                &mut matched_from_ids,
                                &mut matched_to_ids,
                            )
                        {
                            pending_ops.push((
                                ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                String::new(),
                            ));
                        }
                    }
                    "w:delText" if should_revert_del_text(&rev_stack) => {
                        pending_ops.push((
                            ByteSpan {
                                start: ev_start,
                                end: ev_start + "<w:delText".len(),
                            },
                            "<w:t".to_string(),
                        ));
                    }
                    "w:delInstrText" if should_revert_del_text(&rev_stack) => {
                        pending_ops.push((
                            ByteSpan {
                                start: ev_start,
                                end: ev_start + "<w:delInstrText".len(),
                            },
                            "<w:instrText".to_string(),
                        ));
                    }
                    t if PROP_CHANGE_TAGS.contains(&t) => {
                        let (matched, _) = matches_target(e);
                        if matched {
                            pending_ops.push((
                                ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                String::new(),
                            ));
                            prop_changes_removed += 1;
                        }
                    }
                    _ => {}
                }
            }
            Event::End(ref e) => {
                let closing_depth = depth;
                depth = depth.saturating_sub(1);
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if prop_snapshot_depth > 0 {
                    if PROP_CHANGE_TAGS.contains(&qn.as_ref()) {
                        prop_snapshot_depth -= 1;
                        if prop_snapshot_depth == 0 {
                            if let Some(pos) = rev_stack
                                .iter()
                                .rposition(|f| f.kind == RevKind::PropChange)
                            {
                                let frame = rev_stack.remove(pos);
                                if frame.matched && !frame.ancestor_deleting {
                                    if let Some(tr) = tr_stack.last_mut() {
                                        if tr.tr_pr_depth.is_some_and(|d| closing_depth == d + 1) {
                                            tr.tr_pr_has_other_children = true;
                                        }
                                    }
                                    let inner_xml = &doc_xml[frame.open_span.end..ev_start];
                                    if qn.as_ref() == "w:pPrChange" {
                                        if let Some((outer, snap_inner)) =
                                            extract_ppr_change_context(
                                                doc_xml, inner_xml, &pr_stack,
                                            )
                                        {
                                            apply_ppr_change_restoration(
                                                &outer,
                                                snap_inner,
                                                &mut pr_replacements,
                                            )?;
                                            pending_ops.push((
                                                ByteSpan {
                                                    start: frame.open_span.start,
                                                    end: ev_end,
                                                },
                                                String::new(),
                                            ));
                                            prop_changes_removed += 1;
                                            continue;
                                        }
                                    } else {
                                        let restored = enclosing_pr_tag_for_change(qn.as_ref())
                                            .and_then(|pt| {
                                                let snap = extract_snapshot_pr(inner_xml, pt)?;
                                                let snap_inner = extract_pr_inner(snap, pt)?;
                                                let (ps, _) = pr_stack
                                                    .iter()
                                                    .rev()
                                                    .find(|(_, t)| *t == pt)
                                                    .copied()?;
                                                let pe = find_matching_pr_end(doc_xml, ps, pt)?;
                                                let (outer_empty, base_span) =
                                                    inspect_outer_pr_base_span(
                                                        doc_xml, ps, pe, pt,
                                                    )?;
                                                Some((outer_empty, base_span, snap, snap_inner))
                                            });
                                        if let Some((outer_empty, base_span, snap, snap_inner)) =
                                            restored
                                        {
                                            if outer_empty {
                                                pr_replacements.push((base_span, snap.to_string()));
                                            } else {
                                                if !base_span.is_empty() || !snap_inner.is_empty() {
                                                    pr_replacements
                                                        .push((base_span, snap_inner.to_string()));
                                                }
                                                pending_ops.push((
                                                    ByteSpan {
                                                        start: frame.open_span.start,
                                                        end: ev_end,
                                                    },
                                                    String::new(),
                                                ));
                                            }
                                            prop_changes_removed += 1;
                                            continue;
                                        }
                                    }
                                    pending_ops.push((
                                        ByteSpan {
                                            start: frame.open_span.start,
                                            end: ev_end,
                                        },
                                        String::new(),
                                    ));
                                    prop_changes_removed += 1;
                                }
                            }
                        }
                    }
                    continue;
                }

                if let Some(tr) = tr_stack.last_mut() {
                    let ins_tag = tr.ins_tag();
                    let del_tag = tr.del_tag();
                    let pr_tag = tr.pr_tag();
                    let elem_tag = if tr.is_cell { "w:tc" } else { "w:tr" };
                    if let Some((tag_s, tag_d, is_ins, matched)) = tr.pending_tr_tag {
                        if closing_depth == tag_d
                            && (qn.as_ref() == ins_tag || qn.as_ref() == del_tag)
                        {
                            tr.pending_tr_tag = None;
                            if matched {
                                if is_ins {
                                    tr.matched_ins = true;
                                    ins_removed += 1;
                                } else {
                                    tr.matched_del = true;
                                    tr.matched_tags.push(ByteSpan {
                                        start: tag_s,
                                        end: ev_end,
                                    });
                                    del_restored += 1;
                                }
                            } else {
                                tr.tr_pr_has_other_children = true;
                            }
                            continue;
                        }
                    }
                    if tr.tr_pr_depth == Some(closing_depth) && qn.as_ref() == pr_tag {
                        tr.tr_pr_depth = None;
                        if let Some(pos) = pr_stack.iter().rposition(|(_, t)| *t == pr_tag) {
                            pr_stack.remove(pos);
                        }
                        if !tr.matched_ins && !tr.matched_tags.is_empty() {
                            if !tr.tr_pr_has_other_children {
                                if let Some(pr_s) = tr.tr_pr_span_start {
                                    pending_ops.push((
                                        ByteSpan {
                                            start: pr_s,
                                            end: ev_end,
                                        },
                                        String::new(),
                                    ));
                                }
                            } else {
                                for sp in &tr.matched_tags {
                                    pending_ops.push((*sp, String::new()));
                                }
                            }
                        }
                        continue;
                    }
                    if tr.tr_depth == closing_depth && qn.as_ref() == elem_tag {
                        if let Some(done_tr) = tr_stack.pop()
                            && done_tr.matched_ins
                        {
                            deleted_tr_spans.push(ByteSpan {
                                start: done_tr.start,
                                end: ev_end,
                            });
                        }
                        continue;
                    }
                }

                if let Some(pr_tag) = pr_tag_name(qn.as_ref()) {
                    if let Some(pos) = pr_stack.iter().rposition(|(_, t)| *t == pr_tag) {
                        pr_stack.remove(pos);
                    }
                    continue;
                }

                if matches!(qn.as_ref(), "w:ins" | "w:moveTo") {
                    let target_kind = if qn.as_ref() == "w:ins" {
                        RevKind::Ins
                    } else {
                        RevKind::MoveTo
                    };
                    if let Some(pos) = rev_stack.iter().rposition(|f| f.kind == target_kind) {
                        let frame = rev_stack.remove(pos);
                        if frame.matched && !frame.ancestor_deleting {
                            let ins_span = ByteSpan {
                                start: frame.open_span.start,
                                end: ev_end,
                            };
                            guard_ins_slice(ins_span.slice(doc_xml), &frame.id)?;
                            pending_ops.push((ins_span, String::new()));
                            ins_removed += 1;
                        }
                    }
                    continue;
                }

                if matches!(qn.as_ref(), "w:del" | "w:moveFrom") {
                    let target_kind = if qn.as_ref() == "w:del" {
                        RevKind::Del
                    } else {
                        RevKind::MoveFrom
                    };
                    if let Some(pos) = rev_stack.iter().rposition(|f| f.kind == target_kind) {
                        let frame = rev_stack.remove(pos);
                        if frame.matched && !frame.ancestor_deleting {
                            pending_ops.push((frame.open_span, String::new()));
                            pending_ops.push((
                                ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                String::new(),
                            ));
                            del_restored += 1;
                        }
                    }
                    continue;
                }

                if let Some(kind) = MoveRangeKind::from_tag(qn.as_ref()) {
                    if let Some(pos) = move_range_stack
                        .iter()
                        .rposition(|(k, _, d, _)| *k == kind && *d == closing_depth)
                    {
                        let (_, start, _, should_delete) = move_range_stack.remove(pos);
                        if should_delete {
                            pending_ops.push((ByteSpan { start, end: ev_end }, String::new()));
                        }
                    }
                    continue;
                }

                if should_revert_del_text(&rev_stack) {
                    if qn.as_ref() == "w:delText" {
                        pending_ops.push((
                            ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                            "</w:t>".to_string(),
                        ));
                    } else if qn.as_ref() == "w:delInstrText" {
                        pending_ops.push((
                            ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                            "</w:instrText>".to_string(),
                        ));
                    }
                }
            }
            _ => {}
        }
    }

    // Keep only outermost non-overlapping pr_replacements, and filter pending_ops
    // so no inner patch overlaps a parent <w:*Pr> replacement.
    pr_replacements.sort_by_key(|(sp, _)| (sp.start, std::cmp::Reverse(sp.end)));
    let mut kept_prs: Vec<(ByteSpan, String)> = Vec::new();
    for (sp, repl) in pr_replacements {
        if kept_prs
            .iter()
            .any(|(outer, _)| sp.start >= outer.start && sp.end <= outer.end)
        {
            continue;
        }
        kept_prs.push((sp, repl));
    }

    let outer_trs = outermost_spans(deleted_tr_spans);
    let mut patches = PatchSet::new();
    let mut applied_ops: Vec<AppliedOp> = Vec::new();
    for sp in &outer_trs {
        patches.delete(*sp);
        applied_ops.push(AppliedOp {
            span: *sp,
            repl_len: 0,
        });
    }
    for (sp, repl) in &kept_prs {
        if outer_trs
            .iter()
            .any(|outer| sp.start >= outer.start && sp.end <= outer.end)
        {
            continue;
        }
        applied_ops.push(AppliedOp {
            span: *sp,
            repl_len: repl.len(),
        });
        patches.replace(*sp, repl.clone());
    }
    pending_ops.sort_by_key(|(sp, _)| (sp.start, std::cmp::Reverse(sp.end)));
    let mut kept_empty_ops: Vec<ByteSpan> = Vec::new();
    for (sp, repl) in pending_ops {
        if outer_trs
            .iter()
            .any(|outer| sp.start >= outer.start && sp.end <= outer.end)
            || kept_prs
                .iter()
                .any(|(outer, _)| sp.start >= outer.start && sp.end <= outer.end)
        {
            continue;
        }
        if repl.is_empty() {
            if kept_empty_ops
                .iter()
                .any(|outer| sp.start >= outer.start && sp.end <= outer.end)
            {
                continue;
            }
            kept_empty_ops.push(sp);
        }
        applied_ops.push(AppliedOp {
            span: sp,
            repl_len: repl.len(),
        });
        patches.replace(sp, repl);
    }

    let had_mutations = !patches.is_empty();
    let updated = patches.apply(doc_xml)?;
    let post_para_origins = if had_mutations {
        applied_ops.sort_by_key(|op| (op.span.start, op.span.end));
        let working_paras = build_working_paras(index, &[], &[]);
        finalize_post_para_origins(working_paras, &applied_ops)
    } else {
        HashMap::new()
    };
    let hazards = audit_post_revision_hazards(
        doc_xml,
        index,
        &updated,
        had_mutations,
        true,
        &post_para_origins,
    )?;

    Ok((
        updated,
        RejectReport {
            ins_removed,
            del_restored,
            prop_changes_removed,
            parts_updated: Vec::new(),
            hazards,
        },
    ))
}

fn pr_tag_name(tag: &str) -> Option<&'static str> {
    match tag {
        "w:rPr" => Some("w:rPr"),
        "w:pPr" => Some("w:pPr"),
        "w:sectPr" => Some("w:sectPr"),
        "w:tblPr" => Some("w:tblPr"),
        "w:tcPr" => Some("w:tcPr"),
        "w:trPr" => Some("w:trPr"),
        "w:tblGrid" => Some("w:tblGrid"),
        _ => None,
    }
}

fn extract_snapshot_pr<'a>(inner_xml: &'a str, pr_tag: &str) -> Option<&'a str> {
    let mut reader = Reader::from_str(inner_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut start = 0usize;
    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().ok()?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => return None,
            Event::Start(ref e) if e.name().as_ref() == pr_tag => {
                if depth == 0 {
                    start = ev_start;
                }
                depth += 1;
            }
            Event::Empty(ref e) if depth == 0 && e.name().as_ref() == pr_tag => {
                return Some(&inner_xml[ev_start..ev_end]);
            }
            Event::End(ref e) if e.name().as_ref() == pr_tag && depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    return Some(&inner_xml[start..ev_end]);
                }
            }
            _ => {}
        }
    }
}

fn find_matching_pr_end(doc_xml: &str, pr_start: usize, pr_tag: &str) -> Option<usize> {
    let mut reader = Reader::from_str(&doc_xml[pr_start..]);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    loop {
        let ev = reader.read_event().ok()?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => return None,
            Event::Start(ref e) if e.name().as_ref() == pr_tag => {
                depth += 1;
            }
            Event::End(ref e) if e.name().as_ref() == pr_tag && depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    return Some(pr_start + ev_end);
                }
            }
            _ => {}
        }
    }
}

fn is_preserved_pr_tail_child(pr_tag: &str, child_tag: &str) -> bool {
    if PROP_CHANGE_TAGS.contains(&child_tag) {
        return true;
    }
    match pr_tag {
        "w:pPr" => matches!(child_tag, "w:rPr" | "w:sectPr"),
        "w:trPr" => matches!(child_tag, "w:ins" | "w:del"),
        "w:tcPr" => matches!(child_tag, "w:cellIns" | "w:cellDel" | "w:cellMerge"),
        "w:rPr" => matches!(child_tag, "w:ins" | "w:del"),
        _ => false,
    }
}

fn extract_pr_inner<'a>(snap: &'a str, pr_tag: &str) -> Option<&'a str> {
    let mut reader = Reader::from_str(snap);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut open_end = 0usize;
    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().ok()?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => return None,
            Event::Empty(ref e) if depth == 0 && e.name().as_ref() == pr_tag => {
                return Some("");
            }
            Event::Start(ref e) if e.name().as_ref() == pr_tag => {
                if depth == 0 {
                    open_end = ev_end;
                }
                depth += 1;
            }
            Event::End(ref e) if depth > 0 && e.name().as_ref() == pr_tag => {
                depth -= 1;
                if depth == 0 {
                    return Some(&snap[open_end..ev_start]);
                }
            }
            _ => {}
        }
    }
}

/// Inspects direct children of `&doc_xml[ps..pe]` (`<w:*Pr>...</w:*Pr>`) and returns
/// `(is_self_closing, base_children_span)` from `outer_open_end` up to the first
/// preserved non-base tail child (or `outer_close_start`).
fn inspect_outer_pr_base_span(
    doc_xml: &str,
    ps: usize,
    pe: usize,
    pr_tag: &str,
) -> Option<(bool, ByteSpan)> {
    let outer = &doc_xml[ps..pe];
    let mut reader = Reader::from_str(outer);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut open_end = 0usize;
    let mut first_tail_start: Option<usize> = None;
    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().ok()?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => return None,
            Event::Empty(ref e) if depth == 0 && e.name().as_ref() == pr_tag => {
                return Some((true, ByteSpan { start: ps, end: pe }));
            }
            Event::Start(ref e) if depth == 0 && e.name().as_ref() == pr_tag => {
                open_end = ps + ev_end;
                depth = 1;
            }
            Event::Start(ref e) => {
                if depth == 1
                    && first_tail_start.is_none()
                    && is_preserved_pr_tail_child(pr_tag, e.name().as_ref())
                {
                    first_tail_start = Some(ps + ev_start);
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                if depth == 1
                    && first_tail_start.is_none()
                    && is_preserved_pr_tail_child(pr_tag, e.name().as_ref())
                {
                    first_tail_start = Some(ps + ev_start);
                }
            }
            Event::End(ref e) if depth > 0 => {
                depth -= 1;
                if depth == 0 && e.name().as_ref() == pr_tag {
                    let base_end = first_tail_start.unwrap_or(ps + ev_start);
                    return Some((
                        false,
                        ByteSpan {
                            start: open_end,
                            end: base_end,
                        },
                    ));
                }
            }
            _ => {}
        }
    }
}

struct OuterPPrTail {
    span: ByteSpan,
    has_revisions: bool,
}

struct OuterPPrInfo {
    base_span: ByteSpan,
    rpr: Option<OuterPPrTail>,
    sect_pr: Option<OuterPPrTail>,
}

fn is_ppr_tail_revision_tag(tag: &str) -> bool {
    PROP_CHANGE_TAGS.contains(&tag) || matches!(tag, "w:ins" | "w:del" | "w:moveFrom" | "w:moveTo")
}

fn extract_ppr_change_context<'a>(
    doc_xml: &str,
    inner_xml: &'a str,
    pr_stack: &[(usize, &'static str)],
) -> Option<(OuterPPrInfo, &'a str)> {
    let snap = extract_snapshot_pr(inner_xml, "w:pPr")?;
    let snap_inner = extract_pr_inner(snap, "w:pPr")?;
    let (ps, _) = pr_stack
        .iter()
        .rev()
        .find(|(_, t)| *t == "w:pPr")
        .copied()?;
    let pe = find_matching_pr_end(doc_xml, ps, "w:pPr")?;
    let outer = inspect_outer_ppr(doc_xml, ps, pe)?;
    Some((outer, snap_inner))
}

fn inspect_outer_ppr(doc_xml: &str, ps: usize, pe: usize) -> Option<OuterPPrInfo> {
    let outer = &doc_xml[ps..pe];
    let mut reader = Reader::from_str(outer);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut open_end = 0usize;
    let mut first_tail_start: Option<usize> = None;
    let mut rpr: Option<OuterPPrTail> = None;
    let mut sect_pr: Option<OuterPPrTail> = None;
    let mut active_tail: Option<(bool, usize, bool)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().ok()?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => return None,
            Event::Empty(ref e) if depth == 0 && e.name().as_ref() == "w:pPr" => {
                return None;
            }
            Event::Start(ref e) if depth == 0 && e.name().as_ref() == "w:pPr" => {
                open_end = ps + ev_end;
                depth = 1;
            }
            Event::Start(ref e) => {
                let tag = e.name();
                let tag_str = tag.as_ref();
                if depth == 1 {
                    if is_preserved_pr_tail_child("w:pPr", tag_str) {
                        first_tail_start.get_or_insert(ps + ev_start);
                    }
                    if tag_str == "w:rPr" && rpr.is_none() {
                        active_tail = Some((true, ps + ev_start, false));
                    } else if tag_str == "w:sectPr" && sect_pr.is_none() {
                        active_tail = Some((false, ps + ev_start, false));
                    }
                } else if depth >= 2
                    && let Some((_, _, ref mut has_rev)) = active_tail
                    && is_ppr_tail_revision_tag(tag_str)
                {
                    *has_rev = true;
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                let tag = e.name();
                let tag_str = tag.as_ref();
                if depth == 1 {
                    if is_preserved_pr_tail_child("w:pPr", tag_str) {
                        first_tail_start.get_or_insert(ps + ev_start);
                    }
                    if tag_str == "w:rPr" && rpr.is_none() {
                        rpr = Some(OuterPPrTail {
                            span: ByteSpan {
                                start: ps + ev_start,
                                end: ps + ev_end,
                            },
                            has_revisions: false,
                        });
                    } else if tag_str == "w:sectPr" && sect_pr.is_none() {
                        sect_pr = Some(OuterPPrTail {
                            span: ByteSpan {
                                start: ps + ev_start,
                                end: ps + ev_end,
                            },
                            has_revisions: false,
                        });
                    }
                } else if depth >= 2
                    && let Some((_, _, ref mut has_rev)) = active_tail
                    && is_ppr_tail_revision_tag(tag_str)
                {
                    *has_rev = true;
                }
            }
            Event::End(ref e) if depth > 0 => {
                depth -= 1;
                if depth == 1
                    && let Some((is_rpr, start, has_rev)) = active_tail.take()
                {
                    let tail = OuterPPrTail {
                        span: ByteSpan {
                            start,
                            end: ps + ev_end,
                        },
                        has_revisions: has_rev,
                    };
                    if is_rpr {
                        rpr = Some(tail);
                    } else {
                        sect_pr = Some(tail);
                    }
                } else if depth == 0 && e.name().as_ref() == "w:pPr" {
                    let base_end = first_tail_start.unwrap_or(ps + ev_start);
                    return Some(OuterPPrInfo {
                        base_span: ByteSpan {
                            start: open_end,
                            end: base_end,
                        },
                        rpr,
                        sect_pr,
                    });
                }
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy)]
enum SnapPPrCapture {
    RPr,
    SectPr,
    Skip,
}

fn split_ppr_snap_inner(
    snap_inner: &str,
) -> Result<(String, Option<&str>, Option<&str>), ReviewError> {
    let mut reader = Reader::from_str(snap_inner);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut base_cursor = 0usize;
    let mut snap_base = String::new();
    let mut snap_rpr: Option<&str> = None;
    let mut snap_sectpr: Option<&str> = None;
    let mut capture: Option<(SnapPPrCapture, usize, usize)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        if let Some((kind, cap_start, mut cap_depth)) = capture.take() {
            match ev {
                Event::Eof => break,
                Event::Start(_) => {
                    cap_depth += 1;
                    capture = Some((kind, cap_start, cap_depth));
                }
                Event::End(_) => {
                    cap_depth -= 1;
                    if cap_depth == 0 {
                        match kind {
                            SnapPPrCapture::RPr => {
                                if snap_rpr.is_none() {
                                    snap_rpr = Some(&snap_inner[cap_start..ev_end]);
                                }
                            }
                            SnapPPrCapture::SectPr => {
                                if snap_sectpr.is_none() {
                                    snap_sectpr = Some(&snap_inner[cap_start..ev_end]);
                                }
                            }
                            SnapPPrCapture::Skip => {}
                        }
                        base_cursor = ev_end;
                    } else {
                        capture = Some((kind, cap_start, cap_depth));
                    }
                }
                _ => {
                    capture = Some((kind, cap_start, cap_depth));
                }
            }
            continue;
        }

        match ev {
            Event::Eof => {
                snap_base.push_str(&snap_inner[base_cursor..]);
                break;
            }
            Event::Start(ref e) if depth == 0 => match e.name().as_ref() {
                "w:rPr" => {
                    snap_base.push_str(&snap_inner[base_cursor..ev_start]);
                    capture = Some((SnapPPrCapture::RPr, ev_start, 1));
                }
                "w:sectPr" => {
                    snap_base.push_str(&snap_inner[base_cursor..ev_start]);
                    capture = Some((SnapPPrCapture::SectPr, ev_start, 1));
                }
                "w:pPrChange" => {
                    snap_base.push_str(&snap_inner[base_cursor..ev_start]);
                    capture = Some((SnapPPrCapture::Skip, ev_start, 1));
                }
                _ => depth += 1,
            },
            Event::Start(_) => depth += 1,
            Event::Empty(ref e) if depth == 0 => match e.name().as_ref() {
                "w:rPr" => {
                    snap_base.push_str(&snap_inner[base_cursor..ev_start]);
                    if snap_rpr.is_none() {
                        snap_rpr = Some(&snap_inner[ev_start..ev_end]);
                    }
                    base_cursor = ev_end;
                }
                "w:sectPr" => {
                    snap_base.push_str(&snap_inner[base_cursor..ev_start]);
                    if snap_sectpr.is_none() {
                        snap_sectpr = Some(&snap_inner[ev_start..ev_end]);
                    }
                    base_cursor = ev_end;
                }
                "w:pPrChange" => {
                    snap_base.push_str(&snap_inner[base_cursor..ev_start]);
                    base_cursor = ev_end;
                }
                _ => {}
            },
            Event::End(_) if depth > 0 => depth -= 1,
            _ => {}
        }
    }

    Ok((snap_base, snap_rpr, snap_sectpr))
}

fn apply_ppr_change_restoration(
    outer: &OuterPPrInfo,
    snap_inner: &str,
    pr_replacements: &mut Vec<(ByteSpan, String)>,
) -> Result<(), ReviewError> {
    let (mut base_repl, snap_rpr, snap_sectpr) = split_ppr_snap_inner(snap_inner)?;
    let mut rpr_patch: Option<(ByteSpan, String)> = None;
    let mut sect_patch: Option<(ByteSpan, String)> = None;

    match (&outer.rpr, snap_rpr) {
        (Some(orpr), Some(srpr)) if !orpr.has_revisions => {
            rpr_patch = Some((orpr.span, srpr.to_string()));
        }
        (Some(_), _) => {}
        (None, Some(srpr)) => {
            base_repl.push_str(srpr);
        }
        (None, None) => {}
    }

    match (&outer.sect_pr, snap_sectpr) {
        (Some(ospr), Some(sspr)) if !ospr.has_revisions => {
            sect_patch = Some((ospr.span, sspr.to_string()));
        }
        (Some(_), _) => {}
        (None, Some(sspr)) => {
            if let Some((_, repl)) = rpr_patch.as_mut() {
                repl.push_str(sspr);
            } else if let Some(orpr) = &outer.rpr {
                sect_patch = Some((
                    ByteSpan {
                        start: orpr.span.end,
                        end: orpr.span.end,
                    },
                    sspr.to_string(),
                ));
            } else {
                base_repl.push_str(sspr);
            }
        }
        (None, None) => {}
    }

    if outer.base_span.is_empty() && !base_repl.is_empty() {
        if let Some((rpr_sp, rpr_repl)) = rpr_patch.as_mut()
            && outer.base_span.end == rpr_sp.start
        {
            *rpr_repl = format!("{base_repl}{rpr_repl}");
            base_repl.clear();
        } else if let Some((sect_sp, sect_repl)) = sect_patch.as_mut()
            && !sect_sp.is_empty()
            && outer.base_span.end == sect_sp.start
        {
            *sect_repl = format!("{base_repl}{sect_repl}");
            base_repl.clear();
        }
    }

    if !outer.base_span.is_empty() || !base_repl.is_empty() {
        pr_replacements.push((outer.base_span, base_repl));
    }
    if let Some(patch) = rpr_patch {
        pr_replacements.push(patch);
    }
    if let Some(patch) = sect_patch {
        pr_replacements.push(patch);
    }
    Ok(())
}

fn guard_ins_slice(ins_slice: &str, id: &str) -> Result<(), ReviewError> {
    let mut reader = Reader::from_str(ins_slice);
    reader.config_mut().trim_text(false);
    loop {
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?
        {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => match e.name().as_ref() {
                "m:oMath" | "m:oMathPara" => {
                    return Err(ReviewError::Edit(format!(
                        "refusing to reject <w:ins> id='{id}' because it contains protected <m:oMath>"
                    )));
                }
                "w:fldChar" | "w:fldSimple" | "w:instrText" => {
                    return Err(ReviewError::Edit(format!(
                        "refusing to reject <w:ins> id='{id}' because it contains protected field/citation markup"
                    )));
                }
                "w:tag" => {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "w:val" {
                            let v = wordx_span::decode_attr_lossy(&attr);
                            if v.contains("ZOTERO")
                                || v.contains("MENDELEY")
                                || v.contains("CITATION")
                            {
                                return Err(ReviewError::Edit(format!(
                                    "refusing to reject <w:ins> id='{id}' because it contains protected citation SDT"
                                )));
                            }
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    Ok(())
}

fn is_eq_label_text(s: &str) -> bool {
    let t = s.trim();
    if t.len() < 3 || t.len() > 24 {
        return false;
    }
    let inner = if let Some(rest) = t.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
        rest.trim()
    } else if let Some(rest) = t.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
        rest.trim()
    } else {
        return false;
    };
    !inner.is_empty()
        && inner.chars().any(|c| c.is_ascii_alphanumeric())
        && inner.split_whitespace().count() <= 2
}

fn is_equation_table_math_replacement(
    orig_xml: &str,
    orig_idx: &DocumentIndex,
    op: &wordx_span::ParagraphSpan,
    post_p: &wordx_span::ParagraphSpan,
) -> bool {
    if !op.in_table || !op.has_math || !post_p.has_math {
        return false;
    }
    if !op.final_text.trim().is_empty() {
        return false;
    }
    let op_xml = op.span.slice(orig_xml);
    if !op_xml.contains("<w:del") {
        return false;
    }
    let (Some(tbl_i), Some(row_i)) = (op.table_idx, op.row_idx) else {
        return false;
    };
    let mut has_eq_label_sibling = false;
    let mut sibling_has_prose = false;
    for other in &orig_idx.paragraphs {
        if other.table_idx != Some(tbl_i) || other.row_idx != Some(row_i) {
            continue;
        }
        if other.col_idx == op.col_idx {
            continue;
        }
        let other_txt = other.final_text.trim();
        let has_seq_field = orig_idx.fields.iter().any(|f| {
            f.para_idx == Some(other.index)
                && f.balanced
                && f.instr_text.to_ascii_uppercase().contains("SEQ")
        });
        if is_eq_label_text(other_txt) || has_seq_field {
            has_eq_label_sibling = true;
        } else if !other_txt.is_empty() && !other.has_math {
            sibling_has_prose = true;
        }
    }
    if has_eq_label_sibling && !sibling_has_prose {
        return true;
    }
    !sibling_has_prose && op_xml.contains(r#"<w:jc w:val="center""#)
}

fn extract_para_text_with_math_placeholder(para_xml: &str, final_view: bool) -> String {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);
    let mut out = String::new();
    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut math_depth = 0usize;
    let mut ins_depth = 0usize;
    let mut del_depth = 0usize;
    let mut in_t = false;
    let mut in_del_t = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qname {
                    "w:p" => p_depth += 1,
                    "w:pPr" if p_depth == 1 => ppr_depth += 1,
                    _ if p_depth != 1 || ppr_depth > 0 => {}
                    "w:ins" | "w:moveTo" => ins_depth += 1,
                    "w:del" | "w:moveFrom" => del_depth += 1,
                    "m:oMath" | "m:oMathPara" => {
                        if math_depth == 0
                            && ((final_view && del_depth == 0) || (!final_view && ins_depth == 0))
                        {
                            out.push('\u{FFFC}');
                        }
                        math_depth += 1;
                    }
                    "w:t" if math_depth == 0 => in_t = true,
                    "w:delText" if math_depth == 0 => in_del_t = true,
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 {
                    continue;
                }
                let qn = e.name();
                let qname = qn.as_ref();
                if p_depth != 1 || ppr_depth > 0 {
                    continue;
                }
                match qname {
                    "m:oMath" | "m:oMathPara"
                        if math_depth == 0
                            && ((final_view && del_depth == 0)
                                || (!final_view && ins_depth == 0)) =>
                    {
                        out.push('\u{FFFC}');
                    }
                    "w:tab" if math_depth == 0 => {
                        if (final_view && del_depth == 0) || (!final_view && ins_depth == 0) {
                            out.push('\t');
                        }
                    }
                    "w:br" | "w:cr" if math_depth == 0 => {
                        if final_view && del_depth == 0 {
                            out.push(' ');
                        } else if !final_view && ins_depth == 0 {
                            if del_depth > 0 {
                                out.push('\n');
                            } else {
                                out.push(' ');
                            }
                        }
                    }
                    "w:noBreakHyphen" if math_depth == 0 => {
                        if (final_view && del_depth == 0) || (!final_view && ins_depth == 0) {
                            out.push('\u{2011}');
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(ref e)) => {
                if fallback_depth > 0 || p_depth != 1 || ppr_depth > 0 || math_depth > 0 {
                    continue;
                }
                let txt = e.xml10_content();
                if final_view {
                    if in_t && del_depth == 0 {
                        out.push_str(txt.as_ref());
                    }
                } else if (in_del_t || in_t) && ins_depth == 0 {
                    out.push_str(txt.as_ref());
                }
            }
            Ok(Event::GeneralRef(ref e)) => {
                if fallback_depth > 0 || p_depth != 1 || ppr_depth > 0 || math_depth > 0 {
                    continue;
                }
                if let Ok(txt) = wordx_span::decode_general_ref(e) {
                    if final_view {
                        if in_t && del_depth == 0 {
                            out.push_str(&txt);
                        }
                    } else if (in_del_t || in_t) && ins_depth == 0 {
                        out.push_str(&txt);
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qname {
                    "w:p" => p_depth = p_depth.saturating_sub(1),
                    "w:pPr" if p_depth == 1 => ppr_depth = ppr_depth.saturating_sub(1),
                    _ if p_depth != 1 || ppr_depth > 0 => {}
                    "w:ins" | "w:moveTo" => ins_depth = ins_depth.saturating_sub(1),
                    "w:del" | "w:moveFrom" => del_depth = del_depth.saturating_sub(1),
                    "m:oMath" | "m:oMathPara" => math_depth = math_depth.saturating_sub(1),
                    "w:t" => in_t = false,
                    "w:delText" => in_del_t = false,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    out
}

fn audit_post_revision_hazards(
    orig_xml: &str,
    orig_idx: &DocumentIndex,
    updated: &str,
    had_mutations: bool,
    is_reject: bool,
    post_para_origins: &HashMap<usize, PostParaOrigin>,
) -> Result<Vec<AcceptHazard>, ReviewError> {
    let mut hazards = Vec::new();
    let parsed_post;
    let post_idx = if had_mutations {
        parsed_post = DocumentIndex::parse(updated)?;
        &parsed_post
    } else {
        orig_idx
    };
    let verb = if is_reject { "rejecting" } else { "accepting" };

    if had_mutations {
        for p in &post_idx.paragraphs {
            let Some(origin) = post_para_origins.get(&p.span.start) else {
                continue;
            };
            if !origin.modified {
                continue;
            }
            let clean = p.final_text.trim();
            if p.has_math && !clean.chars().any(|c| c.is_alphanumeric()) {
                let had_orig_text = origin.orig_indices.iter().any(|&oi| {
                    orig_idx.paragraphs.get(oi).is_some_and(|op| {
                        op.has_revisions
                            && if is_reject {
                                !op.final_text.trim().is_empty()
                            } else {
                                !op.original_text.trim().is_empty()
                                    && !is_equation_table_math_replacement(
                                        orig_xml, orig_idx, op, p,
                                    )
                            }
                    })
                });
                if had_orig_text {
                    hazards.push(AcceptHazard {
                        code: "H001".to_string(),
                        para_idx: Some(p.index),
                        message: format!(
                            "possible orphan <m:oMath> remaining after {verb} revisions"
                        ),
                        snippet: p.span.slice(updated).chars().take(120).collect(),
                    });
                }
            }

            let any_math = p.has_math
                || origin
                    .orig_indices
                    .iter()
                    .any(|&oi| orig_idx.paragraphs.get(oi).is_some_and(|op| op.has_math));
            let (pre_h002, pre_h003) = origin
                .orig_indices
                .iter()
                .filter_map(|&oi| orig_idx.paragraphs.get(oi))
                .fold((0usize, 0usize), |(h2, h3), op| {
                    let owned;
                    let base_text = if any_math {
                        owned = extract_para_text_with_math_placeholder(
                            op.span.slice(orig_xml),
                            is_reject,
                        );
                        owned.trim()
                    } else if is_reject {
                        op.final_text.trim()
                    } else {
                        op.original_text.trim()
                    };
                    (
                        h2 + count_double_spaces(base_text),
                        h3 + count_space_before_punct(base_text),
                    )
                });
            let post_owned;
            let post_text = if any_math {
                post_owned = extract_para_text_with_math_placeholder(p.span.slice(updated), true);
                post_owned.trim()
            } else {
                clean
            };
            let post_h002 = count_double_spaces(post_text);
            let post_h003 = count_space_before_punct(post_text);

            if post_h002 > pre_h002 {
                hazards.push(AcceptHazard {
                    code: "H002".to_string(),
                    para_idx: Some(p.index),
                    message: format!("double space '  ' detected after {verb} revisions"),
                    snippet: clean.chars().take(100).collect(),
                });
            }
            if post_h003 > pre_h003 {
                hazards.push(AcceptHazard {
                    code: "H003".to_string(),
                    para_idx: Some(p.index),
                    message: format!(
                        "stray space before punctuation (' .', ' ,', or ' ;') after {verb} revisions"
                    ),
                    snippet: clean.chars().take(100).collect(),
                });
            }
        }
    }

    for dup_id in &post_idx.revision_stats.duplicate_rev_ids {
        hazards.push(AcceptHazard {
            code: "H004".to_string(),
            para_idx: None,
            message: format!("duplicate revision w:id='{dup_id}' remaining after {verb} revisions"),
            snippet: format!(r#"w:id="{dup_id}""#),
        });
    }
    for unpaired in &post_idx.revision_stats.unpaired_move_markers {
        hazards.push(AcceptHazard {
            code: "H005".to_string(),
            para_idx: None,
            message: format!(
                "unpaired move range marker '{unpaired}' remaining after {verb} revisions"
            ),
            snippet: unpaired.clone(),
        });
    }

    Ok(hazards)
}

/// Surgically removes `<w:commentRangeStart/>`, `<w:commentRangeEnd/>`, and
/// `<w:commentReference/>` runs from `word/document.xml` without touching root namespaces.
pub fn strip_comments_from_document_xml(doc_xml: &str) -> Result<(String, usize), ReviewError> {
    crate::comments::strip_comment_markers_in_doc_xml(doc_xml, None)
}

const COMMENT_REL_TYPES: [&str; 4] = [
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments",
    "http://schemas.microsoft.com/office/2011/relationships/commentsExtended",
    "http://schemas.microsoft.com/office/2016/09/relationships/commentsIds",
    "http://schemas.microsoft.com/office/2018/08/relationships/commentsExtensible",
];

const COMMENT_PART_PATHS: [&str; 4] = [
    "word/comments.xml",
    "word/commentsExtended.xml",
    "word/commentsIds.xml",
    "word/commentsExtensible.xml",
];

/// Removes `comments*.xml` relationships from `word/_rels/document.xml.rels`.
pub fn strip_comment_entries_from_rels(rels_xml: &str) -> Result<String, ReviewError> {
    strip_empty_tags_matching(rels_xml, "Relationship", |attrs| {
        attrs.iter().any(|(k, v)| {
            (k == "Target"
                && COMMENT_PART_PATHS.contains(
                    &crate::sanitize::resolve_rel_target("word/document.xml", v).as_str(),
                ))
                || (k == "Type" && COMMENT_REL_TYPES.contains(&v.as_str()))
        })
    })
}

/// Removes `/word/comments*.xml` overrides from `[Content_Types].xml`.
pub fn strip_comment_entries_from_content_types(ct_xml: &str) -> Result<String, ReviewError> {
    strip_empty_tags_matching(ct_xml, "Override", |attrs| {
        attrs.iter().any(|(k, v)| {
            k == "PartName" && COMMENT_PART_PATHS.contains(&v.trim_start_matches('/'))
        })
    })
}

fn strip_empty_tags_matching<F>(xml: &str, tag: &str, pred: F) -> Result<String, ReviewError>
where
    F: Fn(&[(String, String)]) -> bool,
{
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut depth = 0usize;
    let mut deleting: Option<(usize, usize)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                depth += 1;
                if deleting.is_none() && e.name().as_ref() == tag {
                    let attrs: Vec<(String, String)> = e
                        .attributes()
                        .flatten()
                        .map(|a| {
                            (
                                a.key.as_ref().to_string(),
                                wordx_span::decode_attr_lossy(&a),
                            )
                        })
                        .collect();
                    if pred(&attrs) {
                        deleting = Some((ev_start, depth));
                    }
                }
            }
            Event::Empty(ref e) if deleting.is_none() && e.name().as_ref() == tag => {
                let attrs: Vec<(String, String)> = e
                    .attributes()
                    .flatten()
                    .map(|a| {
                        (
                            a.key.as_ref().to_string(),
                            wordx_span::decode_attr_lossy(&a),
                        )
                    })
                    .collect();
                if pred(&attrs) {
                    patches.delete(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                }
            }
            Event::End(ref e) => {
                let closing_depth = depth;
                depth = depth.saturating_sub(1);
                if let Some((start, del_depth)) = deleting
                    && closing_depth == del_depth
                    && e.name().as_ref() == tag
                {
                    patches.delete(ByteSpan { start, end: ev_end });
                    deleting = None;
                }
            }
            _ => {}
        }
    }

    Ok(patches.apply(xml)?)
}

/// Hex RGB colors commonly introduced by reviewers or Track Changes exports outside hyperlinks.
pub const REVIEW_MARKUP_HEX_COLORS: [&str; 6] =
    ["FF0000", "C00000", "0000FF", "0070C0", "B5082E", "9E0B0F"];

/// Options controlling clean manuscript export from a tracked/reviewed `.docx`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportCleanOptions {
    pub strip_hidden: bool,
    pub strip_comments: bool,
    pub normalize_review_colors: bool,
    pub dry_run: bool,
    pub expected_sha256: Option<String>,
}

impl Default for ExportCleanOptions {
    fn default() -> Self {
        Self {
            strip_hidden: true,
            strip_comments: true,
            normalize_review_colors: false,
            dry_run: false,
            expected_sha256: None,
        }
    }
}

/// Summary produced by `wordx review export-clean`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExportCleanReport {
    pub source: String,
    pub output: String,
    pub dry_run: bool,
    pub revisions_accepted: usize,
    pub comments_stripped: usize,
    pub hidden_runs_stripped: usize,
    pub review_color_runs_cleaned: usize,
    pub remaining_review_color_runs: usize,
    pub parts_cleaned: Vec<String>,
    pub hazards: Vec<AcceptHazard>,
    pub warnings: Vec<String>,
}

fn is_review_markup_hex(raw: &str) -> bool {
    let trimmed = raw.trim().trim_start_matches('#');
    trimmed.len() == 6
        && REVIEW_MARKUP_HEX_COLORS
            .iter()
            .any(|hex| trimmed.eq_ignore_ascii_case(hex))
}

fn is_hyperlink_rstyle(e: &quick_xml::events::BytesStart<'_>) -> bool {
    for attr in e.attributes().flatten() {
        if attr.key.local_name().as_ref() == "val"
            && wordx_span::decode_attr_lossy(&attr)
                .trim()
                .eq_ignore_ascii_case("Hyperlink")
        {
            return true;
        }
    }
    false
}

fn color_val_is_review_markup(e: &quick_xml::events::BytesStart<'_>) -> bool {
    for attr in e.attributes().flatten() {
        if attr.key.local_name().as_ref() == "val" {
            return is_review_markup_hex(&wordx_span::decode_attr_lossy(&attr));
        }
    }
    false
}

/// Scans an OOXML part for stray reviewer color overrides (`REVIEW_MARKUP_HEX_COLORS`)
/// outside `<w:hyperlink>`, `<w:rStyle w:val="Hyperlink"/>`, `<mc:Fallback>`, and `<m:oMath>`.
///
/// Returns `(updated_xml, cleaned_runs, remaining_runs)`. When `normalize` is `false`,
/// `updated_xml` equals the input, `cleaned_runs` is `0`, and `remaining_runs` reports
/// the number of runs holding review-colored overrides. When `normalize` is `true`, each
/// matching `<w:color .../>` override is removed via `PatchSet` so runs inherit normal styling.
pub fn scan_and_clean_review_colors(
    xml: &str,
    normalize: bool,
) -> Result<(String, usize, usize), ReviewError> {
    struct StoryColorScope {
        txbx_depth: usize,
        math_depth: usize,
        hyperlink_depth: usize,
        pr_change_depth: usize,
    }

    struct RunColorState {
        run_depth: usize,
        rpr_depth: usize,
        is_hyperlink: bool,
        review_color_spans: Vec<ByteSpan>,
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();

    let mut depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut scopes: Vec<StoryColorScope> = vec![StoryColorScope {
        txbx_depth: 0,
        math_depth: 0,
        hyperlink_depth: 0,
        pr_change_depth: 0,
    }];
    let mut run_stack: Vec<RunColorState> = Vec::new();
    let mut pending_color_start: Option<(usize, usize)> = None;
    let mut matched_runs = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                depth += 1;
                let qname = e.name();
                let qn = qname.as_ref();

                if qn == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qn == "w:txbxContent" {
                    scopes.push(StoryColorScope {
                        txbx_depth: depth,
                        math_depth: 0,
                        hyperlink_depth: 0,
                        pr_change_depth: 0,
                    });
                    continue;
                }
                if let Some(scope) = scopes.last_mut() {
                    if qn == "m:oMath" || qn == "m:oMathPara" {
                        scope.math_depth += 1;
                    } else if qn == "w:hyperlink" {
                        scope.hyperlink_depth += 1;
                    } else if qn.starts_with("w:") && qn.ends_with("PrChange") {
                        scope.pr_change_depth += 1;
                    } else if scope.math_depth == 0
                        && scope.hyperlink_depth == 0
                        && scope.pr_change_depth == 0
                    {
                        if qn == "w:r" {
                            run_stack.push(RunColorState {
                                run_depth: depth,
                                rpr_depth: 0,
                                is_hyperlink: false,
                                review_color_spans: Vec::new(),
                            });
                        } else if let Some(top) = run_stack.last_mut() {
                            if qn == "w:rPr" && top.rpr_depth == 0 && depth == top.run_depth + 1 {
                                top.rpr_depth = depth;
                            } else if top.rpr_depth > 0 && depth == top.rpr_depth + 1 {
                                if qn == "w:rStyle" && is_hyperlink_rstyle(e) {
                                    top.is_hyperlink = true;
                                } else if qn == "w:color" && color_val_is_review_markup(e) {
                                    pending_color_start = Some((ev_start, depth));
                                }
                            }
                        }
                    }
                }
            }
            Event::Empty(ref e) => {
                let qname = e.name();
                let qn = qname.as_ref();
                let child_depth = depth + 1;
                if fallback_depth == 0
                    && let Some(scope) = scopes.last()
                    && scope.math_depth == 0
                    && scope.hyperlink_depth == 0
                    && scope.pr_change_depth == 0
                    && qn != "mc:Fallback"
                    && let Some(top) = run_stack.last_mut()
                    && top.rpr_depth > 0
                    && child_depth == top.rpr_depth + 1
                {
                    if qn == "w:rStyle" && is_hyperlink_rstyle(e) {
                        top.is_hyperlink = true;
                    } else if qn == "w:color" && color_val_is_review_markup(e) {
                        top.review_color_spans.push(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    }
                }
            }
            Event::End(ref e) => {
                let closing_depth = depth;
                depth = depth.saturating_sub(1);
                let qname = e.name();
                let qn = qname.as_ref();

                if qn == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qn == "w:txbxContent"
                    && scopes
                        .last()
                        .is_some_and(|s| s.txbx_depth == closing_depth && s.txbx_depth > 0)
                {
                    scopes.pop();
                    continue;
                }

                if let Some((c_start, c_depth)) = pending_color_start
                    && closing_depth == c_depth
                    && qn == "w:color"
                {
                    if let Some(top) = run_stack.last_mut() {
                        top.review_color_spans.push(ByteSpan {
                            start: c_start,
                            end: ev_end,
                        });
                    }
                    pending_color_start = None;
                }

                if let Some(scope) = scopes.last_mut() {
                    if qn == "m:oMath" || qn == "m:oMathPara" {
                        scope.math_depth = scope.math_depth.saturating_sub(1);
                    } else if qn == "w:hyperlink" {
                        scope.hyperlink_depth = scope.hyperlink_depth.saturating_sub(1);
                    } else if qn.starts_with("w:") && qn.ends_with("PrChange") {
                        scope.pr_change_depth = scope.pr_change_depth.saturating_sub(1);
                    } else if let Some(top) = run_stack.last_mut() {
                        if top.rpr_depth == closing_depth && qn == "w:rPr" {
                            top.rpr_depth = 0;
                        } else if qn == "w:r" && top.run_depth == closing_depth {
                            if let Some(done) = run_stack.pop() {
                                if !done.is_hyperlink && !done.review_color_spans.is_empty() {
                                    matched_runs += 1;
                                    if normalize {
                                        for sp in done.review_color_spans {
                                            patches.delete(sp);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if !normalize || matched_runs == 0 {
        return Ok((xml.to_string(), 0, matched_runs));
    }
    let out = patches.apply(xml)?;
    verify_well_formed_xml(&out)?;
    Ok((out, matched_runs, 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordx_cite::validate_citations;

    const MULTI_REV_DOC: &str = concat!(
        r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" mc:Ignorable="w14" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"><w:body>"#,
        r#"<w:p><w:r><w:t xml:space="preserve">The </w:t></w:r><w:del w:id="1" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:delText xml:space="preserve">old </w:delText></w:r></w:del><w:ins w:id="2" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t xml:space="preserve">new </w:t></w:r></w:ins><w:r><w:t>value.</w:t></w:r></w:p>"#,
        r#"<w:p><w:pPr><w:rPr><w:ins w:id="3" w:author="Bob" w:date="2026-11-02T00:00:00Z"/></w:rPr></w:pPr><w:ins w:id="4" w:author="Bob" w:date="2026-11-02T00:00:00Z"><w:r><w:t>Added para</w:t></w:r></w:ins></w:p>"#,
        r#"<w:p><w:del w:id="5" w:author="Bob" w:date="2026-11-02T00:00:00Z"><w:r><w:delText xml:space="preserve">Keep </w:delText></w:r></w:del><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"c1","citationItems":[{"id":1}]} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        r#"</w:body></w:document>"#
    );

    #[test]
    fn lists_revisions_with_metadata_and_para_idx() {
        let idx = DocumentIndex::parse(MULTI_REV_DOC).unwrap();
        let entries = list_revisions(MULTI_REV_DOC, &idx);
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].id, "1");
        assert_eq!(entries[0].kind, "del");
        assert_eq!(entries[0].author, "Alice");
        assert_eq!(entries[0].para_idx, Some(0));
        assert_eq!(entries[0].text, "old ");

        assert_eq!(entries[1].id, "2");
        assert_eq!(entries[1].kind, "ins");
        assert_eq!(entries[1].text, "new ");

        assert_eq!(entries[2].id, "3");
        assert_eq!(entries[2].kind, "ins");
        assert_eq!(entries[2].author, "Bob");
        assert_eq!(entries[2].para_idx, Some(1));
        assert_eq!(entries[2].text, "");

        assert_eq!(entries[3].id, "4");
        assert_eq!(entries[3].text, "Added para");

        assert_eq!(entries[4].id, "5");
        assert_eq!(entries[4].para_idx, Some(2));
    }

    #[test]
    fn accept_revisions_filters_by_author_and_id() {
        let idx = DocumentIndex::parse(MULTI_REV_DOC).unwrap();
        let filter_alice = RevisionFilter {
            ids: vec![],
            author: Some("Alice".to_string()),
        };
        let (out1, rep1) = accept_revisions(MULTI_REV_DOC, &idx, &filter_alice).unwrap();
        assert_eq!(rep1.del_removed, 1);
        assert_eq!(rep1.ins_unwrapped, 1);
        let idx1 = DocumentIndex::parse(&out1).unwrap();
        assert_eq!(idx1.paragraphs[0].final_text, "The new value.");
        assert!(!idx1.paragraphs[0].has_revisions);
        // Bob's revisions remain untouched
        assert_eq!(idx1.revision_stats.ins_count, 2);
        assert_eq!(idx1.revision_stats.del_count, 1);

        let filter_id = RevisionFilter {
            ids: vec!["5".to_string()],
            author: None,
        };
        let (out2, rep2) = accept_revisions(&out1, &idx1, &filter_id).unwrap();
        assert_eq!(rep2.del_removed, 1);
        assert!(validate_citations(&out2, &DocumentIndex::parse(&out2).unwrap()).is_ok());
    }

    #[test]
    fn reject_revisions_unwraps_del_and_removes_ins_preserving_citations_and_math() {
        let idx = DocumentIndex::parse(MULTI_REV_DOC).unwrap();
        let empty = RevisionFilter::default();
        assert!(reject_revisions(MULTI_REV_DOC, &idx, &empty, false).is_err());

        let (rejected, rep) = reject_revisions(MULTI_REV_DOC, &idx, &empty, true).unwrap();
        assert_eq!(rep.ins_removed, 3);
        assert_eq!(rep.del_restored, 2);
        assert!(!rejected.contains("<w:ins ") && !rejected.contains("<w:ins>"));
        assert!(!rejected.contains("<w:del ") && !rejected.contains("<w:del>"));
        assert!(!rejected.contains("<w:delText"));

        let idx2 = DocumentIndex::parse(&rejected).unwrap();
        assert_eq!(idx2.revision_stats.ins_count, 0);
        assert_eq!(idx2.revision_stats.del_count, 0);
        assert_eq!(idx2.paragraphs[0].final_text, "The old value.");
        assert_eq!(idx2.paragraphs[2].final_text, "Keep 1");
        assert!(
            idx2.math_spans[0]
                .span
                .slice(&rejected)
                .contains("<m:oMath>")
        );
        assert!(validate_citations(&rejected, &idx2).is_ok());
    }

    #[test]
    fn reject_revisions_guards_protected_ins_and_detects_orphan_math() {
        let doc_math_ins = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:ins w:id="1" w:author="A" w:date="2026-11-01T00:00:00Z"><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:ins></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc_math_ins).unwrap();
        let err = reject_revisions(doc_math_ins, &idx, &RevisionFilter::default(), true);
        assert!(err.is_err());

        let doc_cite_ins = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:ins w:id="2" w:author="A" w:date="2026-11-01T00:00:00Z"><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN ZOTERO_ITEM </w:instrText></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:ins></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx_c = DocumentIndex::parse(doc_cite_ins).unwrap();
        assert!(reject_revisions(doc_cite_ins, &idx_c, &RevisionFilter::default(), true).is_err());

        let doc_orphan_math = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:ins w:id="3" w:author="A" w:date="2026-11-01T00:00:00Z"><w:r><w:t xml:space="preserve">Inserted text </w:t></w:r></w:ins><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx_o = DocumentIndex::parse(doc_orphan_math).unwrap();
        let (_out, rep) =
            reject_revisions(doc_orphan_math, &idx_o, &RevisionFilter::default(), true).unwrap();
        assert!(rep.hazards.iter().any(|h| h.code == "H001"));
    }

    #[test]
    fn nested_track_changes_list_accept_and_reject_selectively_and_fully() {
        let nested_doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p>"#,
            r#"<w:ins w:id="10" w:author="Alice" w:date="2026-11-01T00:00:00Z">"#,
            r#"<w:r><w:t xml:space="preserve">alpha </w:t></w:r>"#,
            r#"<w:del w:id="11" w:author="Bob" w:date="2026-11-02T00:00:00Z"><w:r><w:delText xml:space="preserve">beta </w:delText></w:r></w:del>"#,
            r#"<w:r><w:t>gamma</w:t></w:r>"#,
            r#"</w:ins>"#,
            r#"</w:p>"#,
            r#"<w:p><w:r><w:rPr><w:b/><w:rPrChange w:id="12" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:rPr><w:i/></w:rPr></w:rPrChange></w:rPr><w:t>styled</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(nested_doc).unwrap();
        let entries = list_revisions(nested_doc, &idx);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].id, "10");
        assert_eq!(entries[0].parent_id, None);
        assert_eq!(entries[0].text, "alpha gamma");
        assert_eq!(entries[1].id, "11");
        assert_eq!(entries[1].kind, "del");
        assert_eq!(entries[1].parent_id.as_deref(), Some("10"));
        assert_eq!(entries[1].text, "beta ");
        assert_eq!(entries[2].id, "12");
        assert_eq!(entries[2].kind, "rPrChange");

        // 1. Accept ONLY Alice (outer w:ins id=10 and rPrChange id=12), leaving Bob's w:del id=11 intact!
        let filter_alice = RevisionFilter {
            ids: vec![],
            author: Some("Alice".to_string()),
        };
        let (acc_alice, rep_a) = accept_revisions(nested_doc, &idx, &filter_alice).unwrap();
        assert_eq!(rep_a.ins_unwrapped, 1);
        assert_eq!(rep_a.prop_changes_removed, 1);
        assert_eq!(rep_a.del_removed, 0);
        let idx_a = DocumentIndex::parse(&acc_alice).unwrap();
        assert_eq!(idx_a.paragraphs[0].final_text, "alpha gamma");
        assert_eq!(idx_a.revision_stats.ins_count, 0);
        assert_eq!(idx_a.revision_stats.del_count, 1);
        assert!(acc_alice.contains("<w:b/>"));
        assert!(!acc_alice.contains("<w:rPrChange"));

        // 2. Accept ONLY Bob (inner w:del id=11), keeping Alice's outer w:ins id=10 balanced!
        let filter_bob = RevisionFilter {
            ids: vec![],
            author: Some("Bob".to_string()),
        };
        let (acc_bob, rep_b) = accept_revisions(nested_doc, &idx, &filter_bob).unwrap();
        assert_eq!(rep_b.del_removed, 1);
        assert_eq!(rep_b.ins_unwrapped, 0);
        let idx_b = DocumentIndex::parse(&acc_bob).unwrap();
        assert_eq!(idx_b.revision_stats.ins_count, 1);
        assert_eq!(idx_b.revision_stats.del_count, 0);
        assert_eq!(idx_b.paragraphs[0].final_text, "alpha gamma");

        // 3. Reject ONLY Bob (inner w:del id=11 inside Alice's w:ins id=10): unwraps w:delText -> w:t inside w:ins!
        let (rej_bob, rep_rb) = reject_revisions(nested_doc, &idx, &filter_bob, false).unwrap();
        assert_eq!(rep_rb.del_restored, 1);
        assert_eq!(rep_rb.ins_removed, 0);
        let idx_rb = DocumentIndex::parse(&rej_bob).unwrap();
        assert_eq!(idx_rb.paragraphs[0].final_text, "alpha beta gamma");
        assert_eq!(idx_rb.revision_stats.ins_count, 1);
        assert_eq!(idx_rb.revision_stats.del_count, 0);

        // 4. Reject ALL: removes outer w:ins (including nested w:del) and restores rPrChange (<w:i/>)!
        let (rej_all, rep_ra) =
            reject_revisions(nested_doc, &idx, &RevisionFilter::default(), true).unwrap();
        assert_eq!(rep_ra.ins_removed, 1);
        assert_eq!(rep_ra.prop_changes_removed, 1);
        let idx_ra = DocumentIndex::parse(&rej_all).unwrap();
        assert_eq!(idx_ra.revision_stats.ins_count, 0);
        assert_eq!(idx_ra.revision_stats.del_count, 0);
        assert_eq!(idx_ra.paragraphs[0].final_text, "");
        assert!(rej_all.contains("<w:rPr><w:i/></w:rPr>"));
        assert!(!rej_all.contains("<w:b/>"));
    }

    #[test]
    fn nested_ins_inside_del_reject_selectively_and_fully() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:del w:id="1" w:author="Alice" w:date="2026-11-01T00:00:00Z">"#,
            r#"<w:r><w:delText xml:space="preserve">keep </w:delText></w:r>"#,
            r#"<w:ins w:id="2" w:author="Bob" w:date="2026-11-02T00:00:00Z"><w:r><w:t>extra</w:t></w:r></w:ins>"#,
            r#"</w:del>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let entries = list_revisions(doc, &idx);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].parent_id.as_deref(), Some("1"));

        let (rej_all, rep) = reject_revisions(doc, &idx, &RevisionFilter::default(), true).unwrap();
        assert_eq!(rep.del_restored, 1);
        assert_eq!(rep.ins_removed, 1);
        let idx2 = DocumentIndex::parse(&rej_all).unwrap();
        assert_eq!(idx2.revision_stats.ins_count, 0);
        assert_eq!(idx2.revision_stats.del_count, 0);
        assert_eq!(idx2.paragraphs[0].final_text, "keep ");
    }

    #[test]
    fn no_op_accept_and_reject_reuse_orig_index_for_hazard_audit() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Double  space .</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let (acc_out, acc_rep) = accept_revisions(
            doc,
            &idx,
            &RevisionFilter {
                ids: vec!["999".to_string()],
                author: None,
            },
        )
        .unwrap();
        assert_eq!(acc_out, doc);
        assert!(acc_rep.hazards.is_empty());

        let (rej_out, rej_rep) = reject_revisions(
            doc,
            &idx,
            &RevisionFilter {
                ids: vec!["999".to_string()],
                author: None,
            },
            false,
        )
        .unwrap();
        assert_eq!(rej_out, doc);
        assert!(rej_rep.hazards.is_empty());

        // Structural checks H004/H005 still run on orig_idx even when !had_mutations,
        // while H001-H003 stay suppressed.
        let doc_struct = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:t>Double  space .</w:t></w:r></w:p>"#,
            r#"<w:p><w:ins w:id="1" w:author="Alice" w:date="2026-01-01T00:00:00Z"><w:r><w:t>a</w:t></w:r></w:ins><w:del w:id="1" w:author="Alice" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>b</w:delText></w:r></w:del><w:moveFromRangeEnd w:id="77"/></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx_s = DocumentIndex::parse(doc_struct).unwrap();
        let (acc_s, acc_s_rep) = accept_revisions(
            doc_struct,
            &idx_s,
            &RevisionFilter {
                ids: vec!["999".to_string()],
                author: None,
            },
        )
        .unwrap();
        assert_eq!(acc_s, doc_struct);
        let acc_codes: Vec<&str> = acc_s_rep.hazards.iter().map(|h| h.code.as_str()).collect();
        assert_eq!(acc_codes, vec!["H004", "H005"]);

        let (rej_s, rej_s_rep) = reject_revisions(
            doc_struct,
            &idx_s,
            &RevisionFilter {
                ids: vec!["999".to_string()],
                author: None,
            },
            false,
        )
        .unwrap();
        assert_eq!(rej_s, doc_struct);
        let rej_codes: Vec<&str> = rej_s_rep.hazards.iter().map(|h| h.code.as_str()).collect();
        assert_eq!(rej_codes, vec!["H004", "H005"]);
    }

    #[test]
    fn move_tracking_range_markers_tbl_grid_change_and_reject_all_work() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Origin: </w:t></w:r><w:moveFromRangeStart w:id="10" w:author="Alice" w:date="2026-11-01T00:00:00Z" w:name="m1"/><w:moveFrom w:id="11" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>moved clause.</w:t></w:r></w:moveFrom><w:moveFromRangeEnd w:id="10"/></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Dest: </w:t></w:r><w:moveToRangeStart w:id="12" w:author="Alice" w:date="2026-11-01T00:00:00Z" w:name="m1"/><w:moveTo w:id="13" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>moved clause.</w:t></w:r></w:moveTo><w:moveToRangeEnd w:id="12"/></w:p>"#,
            r#"<w:tbl><w:tblGrid><w:gridCol w:w="5000"/><w:gridCol w:w="4000"/><w:tblGridChange w:id="14" w:author="Bob" w:date="2026-11-02T00:00:00Z"><w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="6000"/></w:tblGrid></w:tblGridChange></w:tblGrid><w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let entries = list_revisions(doc, &idx);
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].kind, "moveFromRangeStart");
        assert_eq!(entries[1].kind, "moveFrom");
        assert_eq!(entries[1].text, "moved clause.");
        assert_eq!(entries[2].kind, "moveToRangeStart");
        assert_eq!(entries[3].kind, "moveTo");
        assert_eq!(entries[3].text, "moved clause.");
        assert_eq!(entries[4].kind, "tblGridChange");

        // 1. Accept all: deletes moveFrom + removes range markers + unwraps moveTo + drops tblGridChange.
        let (acc_all, rep_a) = accept_all_revisions(doc, &idx).unwrap();
        assert_eq!(rep_a.del_removed, 1);
        assert_eq!(rep_a.ins_unwrapped, 1);
        assert_eq!(rep_a.prop_changes_removed, 1);
        assert!(!acc_all.contains("moveFrom"));
        assert!(!acc_all.contains("moveTo"));
        assert!(!acc_all.contains("tblGridChange"));
        assert!(acc_all.contains(r#"w:w="5000""#));
        let idx_a = DocumentIndex::parse(&acc_all).unwrap();
        assert_eq!(idx_a.paragraphs[0].final_text, "Origin: ");
        assert_eq!(idx_a.paragraphs[1].final_text, "Dest: moved clause.");

        // 2. Reject all: unwraps moveFrom + deletes moveTo + removes range markers + restores old tblGrid!
        let (rej_all, rep_r) = reject_all_revisions(doc, &idx).unwrap();
        assert_eq!(rep_r.del_restored, 1);
        assert_eq!(rep_r.ins_removed, 1);
        assert_eq!(rep_r.prop_changes_removed, 1);
        assert!(!rej_all.contains("moveFrom"));
        assert!(!rej_all.contains("moveTo"));
        assert!(!rej_all.contains("tblGridChange"));
        assert!(rej_all.contains(r#"w:w="3000""#));
        assert!(rej_all.contains(r#"w:w="6000""#));
        assert!(!rej_all.contains(r#"w:w="5000""#));
        let idx_r = DocumentIndex::parse(&rej_all).unwrap();
        assert_eq!(idx_r.paragraphs[0].final_text, "Origin: moved clause.");
        assert_eq!(idx_r.paragraphs[1].final_text, "Dest: ");

        // 3. Author-filtered accept of Alice leaves Bob's tblGridChange intact and cleans paired RangeEnds!
        let alice_only = RevisionFilter {
            ids: vec![],
            author: Some("Alice".to_string()),
        };
        let (acc_alice, rep_alice) = accept_revisions(doc, &idx, &alice_only).unwrap();
        assert_eq!(rep_alice.del_removed, 1);
        assert_eq!(rep_alice.ins_unwrapped, 1);
        assert_eq!(rep_alice.prop_changes_removed, 0);
        assert!(!acc_alice.contains("moveFromRangeEnd"));
        assert!(!acc_alice.contains("moveToRangeEnd"));
        assert!(acc_alice.contains("<w:tblGridChange"));

        // 4. Rejecting a moveTo containing <m:oMath> is safely refused.
        let math_move = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:moveTo w:id="20" w:author="A" w:date="2026-11-01T00:00:00Z"><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:moveTo></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_m = DocumentIndex::parse(math_move).unwrap();
        assert!(reject_all_revisions(math_move, &idx_m).is_err());
    }

    #[test]
    fn paired_move_range_markers_are_removed_without_orphans_on_accept_and_reject() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">From: </w:t></w:r>"#,
            r#"<w:moveFromRangeStart w:id="10" w:author="Alice" w:date="2026-11-01T00:00:00Z" w:name="m1"></w:moveFromRangeStart>"#,
            r#"<w:moveFrom w:id="11" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>alpha</w:t></w:r></w:moveFrom>"#,
            r#"<w:moveFromRangeEnd w:id="10"></w:moveFromRangeEnd></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">To: </w:t></w:r>"#,
            r#"<w:moveToRangeStart w:id="12" w:author="Alice" w:date="2026-11-01T00:00:00Z" w:name="m1"></w:moveToRangeStart>"#,
            r#"<w:moveTo w:id="13" w:author="Alice" w:date="2026-11-01T00:00:00Z"><w:r><w:t>alpha</w:t></w:r></w:moveTo>"#,
            r#"<w:moveToRangeEnd w:id="12"></w:moveToRangeEnd>"#,
            r#"<w:moveFromRangeStart w:id="20" w:author="Bob" w:date="2026-11-01T00:00:00Z" w:name="m2"></w:moveFromRangeStart>"#,
            r#"<w:moveFromRangeEnd w:id="20"></w:moveFromRangeEnd></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        let (acc_all, _) = accept_all_revisions(doc, &idx).unwrap();
        wordx_span::verify_well_formed_xml(&acc_all).unwrap();
        assert!(!acc_all.contains("moveFromRangeStart"));
        assert!(!acc_all.contains("moveFromRangeEnd"));
        assert!(!acc_all.contains("moveToRangeStart"));
        assert!(!acc_all.contains("moveToRangeEnd"));
        let idx_a = DocumentIndex::parse(&acc_all).unwrap();
        assert_eq!(idx_a.paragraphs[0].final_text, "From: ");
        assert_eq!(idx_a.paragraphs[1].final_text, "To: alpha");

        let (rej_all, _) = reject_all_revisions(doc, &idx).unwrap();
        wordx_span::verify_well_formed_xml(&rej_all).unwrap();
        assert!(!rej_all.contains("moveFromRangeStart"));
        assert!(!rej_all.contains("moveFromRangeEnd"));
        assert!(!rej_all.contains("moveToRangeStart"));
        assert!(!rej_all.contains("moveToRangeEnd"));
        let idx_r = DocumentIndex::parse(&rej_all).unwrap();
        assert_eq!(idx_r.paragraphs[0].final_text, "From: alpha");
        assert_eq!(idx_r.paragraphs[1].final_text, "To: ");

        let alice_only = RevisionFilter {
            ids: vec![],
            author: Some("Alice".to_string()),
        };
        let (acc_alice, _) = accept_revisions(doc, &idx, &alice_only).unwrap();
        wordx_span::verify_well_formed_xml(&acc_alice).unwrap();
        assert!(!acc_alice.contains(r#"w:id="10""#));
        assert!(!acc_alice.contains(r#"w:id="12""#));
        assert!(acc_alice.contains(r#"<w:moveFromRangeStart w:id="20""#));
        assert!(acc_alice.contains(r#"<w:moveFromRangeEnd w:id="20"></w:moveFromRangeEnd>"#));

        let (rej_alice, _) = reject_revisions(doc, &idx, &alice_only, false).unwrap();
        wordx_span::verify_well_formed_xml(&rej_alice).unwrap();
        assert!(!rej_alice.contains(r#"w:id="10""#));
        assert!(!rej_alice.contains(r#"w:id="12""#));
        assert!(rej_alice.contains(r#"<w:moveFromRangeStart w:id="20""#));
        assert!(rej_alice.contains(r#"<w:moveFromRangeEnd w:id="20"></w:moveFromRangeEnd>"#));
    }

    #[test]
    fn summarizes_revisions_per_author_word_deltas_and_hotspots() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:ins w:id="1" w:author="Alice" w:date="2026-12-01T00:00:00Z"><w:r><w:t>three added words</w:t></w:r></w:ins>"#,
            r#"<w:del w:id="2" w:author="Alice" w:date="2026-12-01T00:01:00Z"><w:r><w:delText>old word</w:delText></w:r></w:del>"#,
            r#"<w:r><w:rPr><w:b/><w:rPrChange w:id="3" w:author="Bob" w:date="2026-12-01T00:02:00Z"><w:rPr/></w:rPrChange></w:rPr><w:t>bold</w:t></w:r></w:p>"#,
            r#"<w:p><w:moveFromRangeStart w:id="10" w:author="Bob" w:date="2026-12-01T00:03:00Z" w:name="m1"/>"#,
            r#"<w:moveFrom w:id="11" w:author="Bob" w:date="2026-12-01T00:03:00Z"><w:r><w:t>moved phrase</w:t></w:r></w:moveFrom><w:moveFromRangeEnd w:id="10"/></w:p>"#,
            r#"<w:p><w:moveToRangeStart w:id="12" w:author="Bob" w:date="2026-12-01T00:03:00Z" w:name="m1"/>"#,
            r#"<w:moveTo w:id="13" w:author="Bob" w:date="2026-12-01T00:03:00Z"><w:r><w:t>moved phrase</w:t></w:r></w:moveTo><w:moveToRangeEnd w:id="12"/>"#,
            r#"<w:del w:id="14" w:author="Bob" w:date="2026-12-01T00:04:00Z"><w:r><w:delText>trim one two</w:delText></w:r></w:del></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let rep = summarize_revisions(doc, &idx, None);

        assert_eq!(rep.total_revisions, 6);
        assert_eq!(rep.insertions, 1);
        assert_eq!(rep.deletions, 2);
        assert_eq!(rep.moves_from, 1);
        assert_eq!(rep.moves_to, 1);
        assert_eq!(rep.format_changes, 1);
        assert_eq!(rep.added_words, 3);
        assert_eq!(rep.deleted_words, 5);
        assert_eq!(rep.net_words, -2);
        assert_eq!(rep.by_author.len(), 2);

        let bob = rep.by_author.iter().find(|a| a.author == "Bob").unwrap();
        assert_eq!(bob.total_revisions, 4);
        assert_eq!(bob.moves_from, 1);
        assert_eq!(bob.moves_to, 1);
        assert_eq!(bob.format_changes, 1);
        assert_eq!(bob.deletions, 1);
        assert_eq!(bob.deleted_words, 3);
        assert_eq!(bob.net_words, -3);

        let alice = rep.by_author.iter().find(|a| a.author == "Alice").unwrap();
        assert_eq!(alice.total_revisions, 2);
        assert_eq!(alice.insertions, 1);
        assert_eq!(alice.deletions, 1);
        assert_eq!(alice.added_words, 3);
        assert_eq!(alice.deleted_words, 2);
        assert_eq!(alice.net_words, 1);

        assert_eq!(rep.hotspots[0].location, "p0");
        assert_eq!(rep.hotspots[0].total_revisions, 3);
        assert_eq!(rep.hotspots[1].location, "p2");

        let alice_only = summarize_revisions(doc, &idx, Some("alice"));
        assert_eq!(alice_only.total_revisions, 2);
        assert_eq!(alice_only.by_author.len(), 1);
        assert_eq!(alice_only.net_words, 1);

        let md = format_revision_summary_markdown(&rep);
        assert!(md.contains("# Revision Summary"));
        assert!(md.contains("| Alice | 2 | 1 | 1 | 0 | 0 | 0 | 3 | 2 | +1 |"));
        assert!(md.contains("| Bob | 4 | 0 | 1 | 1 | 1 | 1 | 0 | 3 | -3 |"));
        assert!(md.contains("| p0 | 3 |"));
    }

    #[test]
    fn scan_and_clean_review_colors_preserves_hyperlinks_math_and_fallback() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
            r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
            r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">"#,
            r#"<w:body><w:p>"#,
            r#"<w:r><w:rPr><w:b/><w:color w:val="FF0000"/></w:rPr><w:t>Red note</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:color w:val="0070c0"/></w:rPr><w:t>Blue note</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:color w:val="0000FF"/><w:rStyle w:val="Hyperlink"/></w:rPr><w:t>Styled link</w:t></w:r>"#,
            r#"<w:hyperlink><w:r><w:rPr><w:color w:val="0000FF"/></w:rPr><w:t>Wrapped link</w:t></w:r></w:hyperlink>"#,
            r#"<mc:Fallback><w:r><w:rPr><w:color w:val="C00000"/></w:rPr><w:t>Fallback</w:t></w:r></mc:Fallback>"#,
            r#"<m:oMath><m:r><w:rPr><w:color w:val="FF0000"/></w:rPr><m:t>x</m:t></m:r></m:oMath>"#,
            r#"<w:r><w:rPr><w:color w:val="1B365D"/></w:rPr><w:t>Brand navy</w:t></w:r>"#,
            r#"</w:p></w:body></w:document>"#
        );

        let (scan_only, cleaned0, rem0) = scan_and_clean_review_colors(doc, false).unwrap();
        assert_eq!(scan_only, doc);
        assert_eq!(cleaned0, 0);
        assert_eq!(rem0, 2);

        let (cleaned_xml, cleaned1, rem1) = scan_and_clean_review_colors(doc, true).unwrap();
        assert_eq!(cleaned1, 2);
        assert_eq!(rem1, 0);
        assert!(!cleaned_xml.contains(r#"w:val="FF0000"/></w:rPr><w:t>Red note"#));
        assert!(!cleaned_xml.contains(r#"w:val="0070c0""#));
        assert!(cleaned_xml.contains("<w:b/>"));
        assert!(cleaned_xml.contains(r#"<w:rStyle w:val="Hyperlink"/>"#));
        assert!(
            cleaned_xml.contains(r#"<w:hyperlink><w:r><w:rPr><w:color w:val="0000FF"/></w:rPr>"#)
        );
        assert!(
            cleaned_xml.contains(r#"<mc:Fallback><w:r><w:rPr><w:color w:val="C00000"/></w:rPr>"#)
        );
        assert!(cleaned_xml.contains(r#"<w:color w:val="1B365D"/>"#));
        verify_well_formed_xml(&cleaned_xml).unwrap();
    }

    #[test]
    fn selective_accept_and_reject_handle_tr_pr_row_ins_and_del() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tr><w:tc><w:p><w:r><w:t>Keep</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:trPr><w:ins w:id="10" w:author="Alice" w:date="2026-01-01T00:00:00Z"/></w:trPr><w:tc><w:p><w:ins w:id="11" w:author="Alice" w:date="2026-01-01T00:00:00Z"><w:r><w:t>AddedRow</w:t></w:r></w:ins></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:trPr><w:cantSplit/><w:del w:id="12" w:author="Bob" w:date="2026-01-01T00:00:00Z"/></w:trPr><w:tc><w:p><w:del w:id="13" w:author="Bob" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>DeletedRow</w:delText></w:r></w:del></w:p></w:tc></w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let revs = list_revisions(doc, &idx);
        assert_eq!(revs.len(), 4);

        // Selective accept Bob removes Bob's deleted row while keeping Alice's inserted row intact.
        let (acc_bob, rep_bob) = accept_revisions(
            doc,
            &idx,
            &RevisionFilter {
                ids: Vec::new(),
                author: Some("Bob".to_string()),
            },
        )
        .unwrap();
        assert!(rep_bob.del_removed >= 1);
        assert!(!acc_bob.contains("DeletedRow"));
        assert!(acc_bob.contains("AddedRow"));
        verify_well_formed_xml(&acc_bob).unwrap();

        // Selective reject Alice removes Alice's inserted row while keeping Bob's deleted row.
        let (rej_alice, rep_alice) = reject_revisions(
            doc,
            &idx,
            &RevisionFilter {
                ids: Vec::new(),
                author: Some("Alice".to_string()),
            },
            false,
        )
        .unwrap();
        assert!(rep_alice.ins_removed >= 1);
        assert!(!rej_alice.contains("AddedRow"));
        assert!(rej_alice.contains("DeletedRow"));
        verify_well_formed_xml(&rej_alice).unwrap();

        // Selective reject Bob restores DeletedRow and strips <w:del/> from <w:trPr> while keeping <w:cantSplit/>.
        let (rej_bob, _) = reject_revisions(
            doc,
            &idx,
            &RevisionFilter {
                ids: Vec::new(),
                author: Some("Bob".to_string()),
            },
            false,
        )
        .unwrap();
        assert!(rej_bob.contains("<w:cantSplit/>"));
        assert!(!rej_bob.contains(r#"w:id="12""#));
        assert!(rej_bob.contains("<w:t>DeletedRow</w:t>"));
        verify_well_formed_xml(&rej_bob).unwrap();
    }

    #[test]
    fn deleted_paragraph_break_merges_on_accept_preserving_sect_pr_and_splits_on_reject() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:rPr><w:del w:id="10" w:author="Alice" w:date="2026-01-01T00:00:00Z"/></w:rPr></w:pPr><w:r><w:t xml:space="preserve">First </w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Heading2"/><w:rPr><w:del w:id="11" w:author="Bob" w:date="2026-01-02T00:00:00Z"/></w:rPr></w:pPr><w:r><w:t xml:space="preserve">Second </w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr><w:r><w:t>Third</w:t></w:r><w:ins w:id="12" w:author="Bob" w:date="2026-01-02T00:00:00Z"><w:r><w:t>!</w:t></w:r></w:ins></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert_eq!(idx.paragraphs.len(), 3);

        // 1. Accept all: merges all 3 paragraphs into 1, keeps Normal style and carries <w:sectPr> safely.
        let (acc_all, rep_all) = accept_all_revisions(doc, &idx).unwrap();
        verify_well_formed_xml(&acc_all).unwrap();
        assert_eq!(rep_all.para_breaks_merged, 2);
        assert_eq!(rep_all.del_removed, 2);
        assert_eq!(rep_all.ins_unwrapped, 1);
        let acc_idx = DocumentIndex::parse(&acc_all).unwrap();
        assert_eq!(acc_idx.paragraphs.len(), 1);
        assert_eq!(acc_idx.paragraphs[0].final_text, "First Second Third!");
        assert!(acc_all.contains(r#"<w:pStyle w:val="Normal"/>"#));
        assert!(acc_all.contains(r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>"#));
        assert!(!acc_all.contains("<w:del"));
        assert!(!acc_all.contains("<w:ins"));

        // 2. Selective accept (Alice only): merges p0+p1 while keeping Bob's <w:del id="11"/> for p1->p2 break.
        let (acc_alice, rep_alice) = accept_revisions(
            doc,
            &idx,
            &RevisionFilter {
                ids: Vec::new(),
                author: Some("Alice".to_string()),
            },
        )
        .unwrap();
        verify_well_formed_xml(&acc_alice).unwrap();
        assert_eq!(rep_alice.para_breaks_merged, 1);
        let alice_idx = DocumentIndex::parse(&acc_alice).unwrap();
        assert_eq!(alice_idx.paragraphs.len(), 2);
        assert!(acc_alice.contains(r#"w:id="11""#));
        assert!(!acc_alice.contains(r#"w:id="10""#));

        // 3. Reject all: strips <w:del/> tags cleanly and keeps paragraphs separate (removes <w:ins id="12">).
        let (rej_all, rep_rej) = reject_all_revisions(doc, &idx).unwrap();
        verify_well_formed_xml(&rej_all).unwrap();
        assert_eq!(rep_rej.del_restored, 2);
        assert_eq!(rep_rej.ins_removed, 1);
        let rej_idx = DocumentIndex::parse(&rej_all).unwrap();
        assert_eq!(rej_idx.paragraphs.len(), 3);
        assert!(!rej_all.contains("<w:del"));
        assert!(!rej_all.contains("!"));
    }

    #[test]
    fn multipart_review_and_mixed_run_comment_stripping() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:commentRangeStart w:id="0"/><w:commentRangeStart w:id="1"/>"#,
            r#"<w:r><w:t>Body text</w:t><w:commentReference w:id="0"/><w:commentReference w:id="1"/></w:r>"#,
            r#"<w:commentRangeEnd w:id="0"/><w:commentRangeEnd w:id="1"/>"#,
            r#"<w:ins w:id="1" w:author="Alice" w:date="2026-01-01T00:00:00Z"><w:r><w:t> added</w:t></w:r></w:ins>"#,
            r#"</w:p></w:body></w:document>"#,
        );
        let footnotes = concat!(
            r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:footnote w:id="1"><w:p><w:del w:id="2" w:author="Bob" w:date="2026-01-02T00:00:00Z"><w:r><w:delText>old note</w:delText></w:r></w:del></w:p></w:footnote>"#,
            r#"</w:footnotes>"#,
        );
        let endnotes = concat!(
            r#"<w:endnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:endnote w:id="1"><w:p><w:ins w:id="3" w:author="Alice" w:date="2026-01-02T00:00:00Z"><w:r><w:t>new endnote</w:t></w:r></w:ins></w:p></w:endnote>"#,
            r#"</w:endnotes>"#,
        );
        let header1 = concat!(
            r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:p><w:commentRangeStart w:id="9"/><w:del w:id="4" w:author="Bob" w:date="2026-01-03T00:00:00Z"><w:r><w:delText>Old Header</w:delText></w:r></w:del><w:commentRangeEnd w:id="9"/><w:r><w:commentReference w:id="9"/></w:r></w:p>"#,
            r#"</w:hdr>"#,
        );
        let footer1 = concat!(
            r#"<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:p><w:ins w:id="5" w:author="Alice" w:date="2026-01-03T00:00:00Z"><w:r><w:t>Footer rev</w:t></w:r></w:ins></w:p>"#,
            r#"</w:ftr>"#,
        );

        let parts = vec![
            ("word/document.xml", doc),
            ("word/footnotes.xml", footnotes),
            ("word/endnotes.xml", endnotes),
            ("word/header1.xml", header1),
            ("word/footer1.xml", footer1),
        ];

        // 1. List and summarize across all 5 parts.
        let listed = list_revisions_in_parts(&parts).unwrap();
        assert_eq!(listed.len(), 5);
        assert_eq!(listed[0].part.as_deref(), Some("word/document.xml"));
        assert_eq!(listed[1].part.as_deref(), Some("word/footnotes.xml"));
        assert_eq!(listed[2].part.as_deref(), Some("word/endnotes.xml"));
        assert_eq!(listed[3].part.as_deref(), Some("word/header1.xml"));
        assert_eq!(listed[4].part.as_deref(), Some("word/footer1.xml"));

        let summary = summarize_revisions_in_parts(&parts, None).unwrap();
        assert_eq!(summary.total_revisions, 5);
        assert_eq!(summary.insertions, 3);
        assert_eq!(summary.deletions, 2);
        assert_eq!(summary.parts_scanned.len(), 5);
        assert!(
            summary
                .hotspots
                .iter()
                .any(|h| h.location == "word/header1.xml:p0")
        );

        // 2. Accept Bob across parts updates ONLY footnotes.xml & header1.xml.
        let (acc_bob_parts, acc_bob_rep) = accept_revisions_in_parts(
            &parts,
            &RevisionFilter {
                ids: Vec::new(),
                author: Some("Bob".to_string()),
            },
        )
        .unwrap();
        assert_eq!(acc_bob_parts.len(), 2);
        assert_eq!(acc_bob_rep.del_removed, 2);
        assert_eq!(
            acc_bob_rep.parts_updated,
            vec!["word/footnotes.xml", "word/header1.xml"]
        );

        // 3. Reject all across parts updates all 5 parts.
        let (rej_parts, rej_rep) =
            reject_revisions_in_parts(&parts, &RevisionFilter::default(), true).unwrap();
        assert_eq!(rej_parts.len(), 5);
        assert_eq!(rej_rep.ins_removed, 3);
        assert_eq!(rej_rep.del_restored, 2);

        // 4. Strip comments handles TWO <w:commentReference/> inside one mixed <w:r> AND header1.xml.
        let (stripped_parts, c_cnt) = strip_comments_in_parts(&parts).unwrap();
        assert_eq!(c_cnt, 9); // doc: 2 start + 2 end + 2 ref = 6; header1: 1 start + 1 end + 1 ref = 3
        assert_eq!(stripped_parts.len(), 2);
        let doc_stripped = &stripped_parts[0].1;
        assert!(doc_stripped.contains("<w:t>Body text</w:t>"));
        assert!(!doc_stripped.contains("commentReference"));
        assert!(!doc_stripped.contains("commentRange"));
        verify_well_formed_xml(doc_stripped).unwrap();
    }

    #[test]
    fn reject_ppr_change_preserves_sectpr_rpr_and_handles_nested_changes() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
            r#"<w:p><w:pPr>"#,
            r#"<w:pStyle w:val="Heading1"/>"#,
            r#"<w:rPr><w:b/><w:rPrChange w:id="2" w:author="Bob" w:date="2026-12-01T00:00:00Z"><w:rPr><w:i/></w:rPr></w:rPrChange></w:rPr>"#,
            r#"<w:sectPr><w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/><w:headerReference w:type="default" r:id="rId5"/><w:sectPrChange w:id="3" w:author="Bob" w:date="2026-12-01T00:00:00Z"><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:headerReference w:type="default" r:id="rId5"/></w:sectPr></w:sectPrChange></w:sectPr>"#,
            r#"<w:pPrChange w:id="1" w:author="Bob" w:date="2026-12-01T00:00:00Z"><w:pPr><w:pStyle w:val="Normal"/></w:pPr></w:pPrChange>"#,
            r#"</w:pPr><w:r><w:t>Section break para</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr>"#,
            r#"<w:jc w:val="center"/>"#,
            r#"<w:rPr><w:ins w:id="4" w:author="Alice" w:date="2026-12-01T00:00:00Z"/></w:rPr>"#,
            r#"<w:sectPr><w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/><w:headerReference w:type="default" r:id="rId6"/></w:sectPr>"#,
            r#"<w:pPrChange w:id="5" w:author="Bob" w:date="2026-12-01T00:00:00Z"><w:pPr><w:jc w:val="left"/></w:pPr></w:pPrChange>"#,
            r#"</w:pPr><w:r><w:t>Second para</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        // Reject Bob only: rejects pPrChange, rPrChange, sectPrChange in one pass while
        // preserving <w:sectPr> (landscape/headers), <w:rPr>, and Alice's <w:ins/> inside <w:rPr>.
        let (rej_bob, rep_bob) = reject_revisions(
            doc,
            &idx,
            &RevisionFilter {
                ids: Vec::new(),
                author: Some("Bob".to_string()),
            },
            false,
        )
        .unwrap();
        verify_well_formed_xml(&rej_bob).unwrap();
        assert_eq!(rep_bob.prop_changes_removed, 4);
        assert!(!rej_bob.contains("<w:pPrChange"));
        assert!(!rej_bob.contains("<w:rPrChange"));
        assert!(!rej_bob.contains("<w:sectPrChange"));
        assert!(rej_bob.contains(r#"<w:pStyle w:val="Normal"/>"#));
        assert!(!rej_bob.contains(r#"<w:pStyle w:val="Heading1"/>"#));
        assert!(rej_bob.contains("<w:rPr><w:i/></w:rPr>"));
        assert!(!rej_bob.contains("<w:b/>"));
        assert!(rej_bob.contains(r#"<w:pgSz w:w="11906" w:h="16838"/>"#));
        assert!(rej_bob.contains(r#"<w:headerReference w:type="default" r:id="rId5"/>"#));
        assert!(rej_bob.contains(r#"<w:jc w:val="left"/>"#));
        assert!(rej_bob.contains(r#"<w:ins w:id="4" w:author="Alice""#));
        assert!(rej_bob.contains(r#"<w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/>"#));
        assert!(rej_bob.contains(r#"<w:headerReference w:type="default" r:id="rId6"/>"#));

        // Reject ALL: also rejects Alice's <w:ins/> inside <w:rPr> without discarding it!
        let (rej_all, rep_all) = reject_all_revisions(doc, &idx).unwrap();
        verify_well_formed_xml(&rej_all).unwrap();
        assert_eq!(rep_all.prop_changes_removed, 4);
        assert_eq!(rep_all.ins_removed, 1);
        assert!(!rej_all.contains("<w:ins"));
        assert!(rej_all.contains(r#"<w:headerReference w:type="default" r:id="rId6"/>"#));
    }

    #[test]
    fn reject_trpr_change_preserves_row_ins_and_del() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tr><w:trPr><w:trHeight w:val="500"/><w:ins w:id="10" w:author="Alice" w:date="2026-12-01T00:00:00Z"/><w:trPrChange w:id="11" w:author="Bob" w:date="2026-12-01T00:00:00Z"><w:trPr><w:trHeight w:val="300"/></w:trPr></w:trPrChange></w:trPr><w:tc><w:p><w:r><w:t>R0</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"<w:tr><w:trPr><w:cantSplit/><w:del w:id="12" w:author="Alice" w:date="2026-12-01T00:00:00Z"/><w:trPrChange w:id="13" w:author="Bob" w:date="2026-12-01T00:00:00Z"><w:trPr><w:tblHeader/></w:trPr></w:trPrChange></w:trPr><w:tc><w:p><w:r><w:t>R1</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();

        // Selective reject of Bob's trPrChange preserves Alice's row <w:ins/> and <w:del/>.
        let (rej_bob, rep_bob) = reject_revisions(
            doc,
            &idx,
            &RevisionFilter {
                ids: Vec::new(),
                author: Some("Bob".to_string()),
            },
            false,
        )
        .unwrap();
        verify_well_formed_xml(&rej_bob).unwrap();
        assert_eq!(rep_bob.prop_changes_removed, 2);
        assert_eq!(rep_bob.ins_removed, 0);
        assert_eq!(rep_bob.del_restored, 0);
        assert!(!rej_bob.contains("<w:trPrChange"));
        assert!(rej_bob.contains(r#"<w:trHeight w:val="300"/>"#));
        assert!(!rej_bob.contains(r#"<w:trHeight w:val="500"/>"#));
        assert!(rej_bob.contains(r#"<w:ins w:id="10" w:author="Alice""#));
        assert!(rej_bob.contains("<w:tblHeader/>"));
        assert!(!rej_bob.contains("<w:cantSplit/>"));
        assert!(rej_bob.contains(r#"<w:del w:id="12" w:author="Alice""#));

        // Reject all on row 1 alone restores <w:tblHeader/> and strips <w:del/>.
        let row1_doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>"#,
            r#"<w:tr><w:trPr><w:del w:id="12" w:author="Alice" w:date="2026-12-01T00:00:00Z"/><w:trPrChange w:id="13" w:author="Bob" w:date="2026-12-01T00:00:00Z"><w:trPr><w:tblHeader/></w:trPr></w:trPrChange></w:trPr><w:tc><w:p><w:r><w:t>R1</w:t></w:r></w:p></w:tc></w:tr>"#,
            r#"</w:tbl></w:body></w:document>"#,
        );
        let idx1 = DocumentIndex::parse(row1_doc).unwrap();
        let (rej_row1, rep_row1) = reject_all_revisions(row1_doc, &idx1).unwrap();
        verify_well_formed_xml(&rej_row1).unwrap();
        assert_eq!(rep_row1.prop_changes_removed, 1);
        assert_eq!(rep_row1.del_restored, 1);
        assert!(!rej_row1.contains("<w:del"));
        assert!(!rej_row1.contains("<w:trPrChange"));
        assert!(rej_row1.contains("<w:tblHeader/>"));
    }

    #[test]
    fn untouched_template_spacing_never_triggers_false_h002_h003() {
        let doc_clean = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>姓  名</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve"> .</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Template . , ;</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">姓  名 </w:t></w:r><w:ins w:id="1" w:author="Alice" w:date="2026-01-01T00:00:00Z"><w:r><w:t>ok</w:t></w:r></w:ins></w:p>"#,
            r#"<w:p><w:ins w:id="4" w:author="Carol" w:date="2026-01-01T00:00:00Z"><w:r><w:t>clean</w:t></w:r></w:ins></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx_clean = DocumentIndex::parse(doc_clean).unwrap();

        let (_, rep_acc_all) = accept_all_revisions(doc_clean, &idx_clean).unwrap();
        assert!(rep_acc_all.hazards.is_empty());

        let (_, rep_rej_all) = reject_all_revisions(doc_clean, &idx_clean).unwrap();
        assert!(rep_rej_all.hazards.is_empty());

        let (_, rep_rej_id) = reject_revisions(
            doc_clean,
            &idx_clean,
            &RevisionFilter {
                ids: vec!["1".to_string()],
                author: None,
            },
            false,
        )
        .unwrap();
        assert!(rep_rej_id.hazards.is_empty());

        // Scoped accept/reject must also skip untouched paragraphs that have revisions by other authors.
        let doc_unmatched = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:t>姓  名</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Template .</w:t></w:r></w:p>"#,
            r#"<w:p><w:ins w:id="1" w:author="Alice" w:date="2026-01-01T00:00:00Z"><w:r><w:t>ok</w:t></w:r></w:ins></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">a </w:t></w:r><w:del w:id="2" w:author="Bob" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>word</w:delText></w:r></w:del><w:r><w:t xml:space="preserve"> b</w:t></w:r></w:p>"#,
            r#"<w:p><w:del w:id="3" w:author="Bob" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>gone</w:delText></w:r></w:del><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx_unmatched = DocumentIndex::parse(doc_unmatched).unwrap();
        let (_, rep_acc_alice) = accept_revisions(
            doc_unmatched,
            &idx_unmatched,
            &RevisionFilter {
                ids: Vec::new(),
                author: Some("Alice".to_string()),
            },
        )
        .unwrap();
        assert!(rep_acc_alice.hazards.is_empty());

        let (_, rep_rej_id1) = reject_revisions(
            doc_unmatched,
            &idx_unmatched,
            &RevisionFilter {
                ids: vec!["1".to_string()],
                author: None,
            },
            false,
        )
        .unwrap();
        assert!(rep_rej_id1.hazards.is_empty());
    }

    #[test]
    fn real_h002_and_h003_still_fire_on_accept_del_and_reject_ins() {
        let doc_accept = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">a </w:t></w:r><w:del w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>word</w:delText></w:r></w:del><w:r><w:t xml:space="preserve"> b</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">word </w:t></w:r><w:del w:id="2" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>gone</w:delText></w:r></w:del><w:r><w:t>.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">foo  bar </w:t></w:r><w:del w:id="3" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>gone</w:delText></w:r></w:del><w:r><w:t xml:space="preserve"> baz</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx_a = DocumentIndex::parse(doc_accept).unwrap();
        let (_, rep_a) = accept_all_revisions(doc_accept, &idx_a).unwrap();
        let codes_a: Vec<(String, Option<usize>)> = rep_a
            .hazards
            .iter()
            .map(|h| (h.code.clone(), h.para_idx))
            .collect();
        assert_eq!(
            codes_a,
            vec![
                ("H002".to_string(), Some(0)),
                ("H003".to_string(), Some(1)),
                ("H002".to_string(), Some(2)),
            ]
        );

        let doc_reject = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">a </w:t></w:r><w:ins w:id="4" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>word</w:t></w:r></w:ins><w:r><w:t xml:space="preserve"> b</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">word </w:t></w:r><w:ins w:id="5" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>added</w:t></w:r></w:ins><w:r><w:t>.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">foo , bar </w:t></w:r><w:ins w:id="6" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:t>added</w:t></w:r></w:ins><w:r><w:t>;</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx_r = DocumentIndex::parse(doc_reject).unwrap();
        let (_, rep_r) = reject_all_revisions(doc_reject, &idx_r).unwrap();
        let codes_r: Vec<(String, Option<usize>)> = rep_r
            .hazards
            .iter()
            .map(|h| (h.code.clone(), h.para_idx))
            .collect();
        assert_eq!(
            codes_r,
            vec![
                ("H002".to_string(), Some(0)),
                ("H003".to_string(), Some(1)),
                ("H003".to_string(), Some(2)),
            ]
        );
    }

    #[test]
    fn merged_para_breaks_and_deleted_rows_preserve_hazard_index_alignment() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:pPr><w:rPr><w:del w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"/></w:rPr></w:pPr><w:r><w:t xml:space="preserve">First </w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve"> second</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:trPr><w:del w:id="2" w:author="A" w:date="2026-01-01T00:00:00Z"/></w:trPr><w:tc><w:p><w:r><w:t>Deleted row</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"<w:p><w:r><w:t>姓  名</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Template .</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">x </w:t></w:r><w:del w:id="3" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>y</w:delText></w:r></w:del><w:r><w:t xml:space="preserve"> z</w:t></w:r></w:p>"#,
            r#"<w:p><w:del w:id="4" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>gone</w:delText></w:r></w:del><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        assert_eq!(idx.paragraphs.len(), 7);
        let (out, rep) = accept_all_revisions(doc, &idx).unwrap();
        verify_well_formed_xml(&out).unwrap();
        assert_eq!(rep.para_breaks_merged, 1);
        let post_idx = DocumentIndex::parse(&out).unwrap();
        assert_eq!(post_idx.paragraphs.len(), 5);
        assert_eq!(post_idx.paragraphs[0].final_text, "First  second");

        // p0 (merged "First  second") -> H002 at 0; post p1 ("姓  名") & p2 ("Template .") -> 0 hazards;
        // post p3 ("x  z") -> H002 at 3; post p4 (orphan math) -> H001 at 4.
        let codes: Vec<(String, Option<usize>)> = rep
            .hazards
            .iter()
            .map(|h| (h.code.clone(), h.para_idx))
            .collect();
        assert_eq!(
            codes,
            vec![
                ("H002".to_string(), Some(0)),
                ("H002".to_string(), Some(3)),
                ("H001".to_string(), Some(4)),
            ]
        );
    }

    #[test]
    fn nested_textbox_edit_does_not_falsely_flag_host_paragraph() {
        let doc = concat!(
            r#"<w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
            r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
            r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
            r#"xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">"#,
            r#"<w:body><w:p>"#,
            r#"<w:r><w:t xml:space="preserve">a </w:t></w:r>"#,
            r#"<w:del w:id="1" w:author="Bob" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>old</w:delText></w:r></w:del>"#,
            r#"<w:r><w:t xml:space="preserve"> b</w:t></w:r>"#,
            r#"<w:r><mc:AlternateContent><mc:Choice Requires="wps"><w:drawing><wp:anchor><wps:wsp><wps:txbx><w:txbxContent>"#,
            r#"<w:p><w:ins w:id="2" w:author="Alice" w:date="2026-01-01T00:00:00Z"><w:r><w:t>box text</w:t></w:r></w:ins></w:p>"#,
            r#"</w:txbxContent></wps:txbx></wps:wsp></wp:anchor></w:drawing></mc:Choice></mc:AlternateContent></w:r>"#,
            r#"</w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let (out, rep) = accept_revisions(
            doc,
            &idx,
            &RevisionFilter {
                ids: Vec::new(),
                author: Some("Alice".to_string()),
            },
        )
        .unwrap();
        verify_well_formed_xml(&out).unwrap();
        assert_eq!(rep.ins_unwrapped, 1);
        assert!(rep.hazards.is_empty());
    }

    #[test]
    fn equation_table_math_replace_has_zero_false_h001_while_prose_del_still_flags() {
        let base = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
            r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">"#,
            r#"<w:body><w:p><w:r><w:t>Intro</w:t></w:r></w:p></w:body></w:document>"#,
        );
        let (with_tbl, num_rep) = crate::xref::insert_numbered_equation(
            base,
            &crate::ParaSelector::Index(0),
            false,
            "E = m c^2",
            &crate::xref::NumberedEqOptions {
                layout: crate::xref::NumberedEqLayout::Table,
                label: Some("1".to_string()),
                seq: true,
            },
        )
        .unwrap();
        let (after_math_rep, _) = crate::rich::replace_math_span(
            &with_tbl,
            &crate::rich::MathSelector::ParaNth {
                para_idx: num_rep.para_idx,
                nth: 0,
            },
            r"E = \gamma m c^2",
            None,
            true,
            "Reviewer",
        )
        .unwrap();
        let idx_tracked = DocumentIndex::parse(&after_math_rep).unwrap();
        let (accepted, rep) = accept_all_revisions(&after_math_rep, &idx_tracked).unwrap();
        verify_well_formed_xml(&accepted).unwrap();
        assert!(
            rep.hazards.is_empty(),
            "expected 0 hazards for equation-table math replacement, got: {:?}",
            rep.hazards
        );
        let post_idx = DocumentIndex::parse(&accepted).unwrap();
        assert_eq!(post_idx.math_spans.len(), 1);
        assert_eq!(post_idx.revision_stats.del_count, 0);
        assert_eq!(post_idx.revision_stats.ins_count, 0);
        assert!(
            crate::lint::lint_document(&accepted, &post_idx, crate::lint::LintProfile::Academic)
                .iter()
                .all(|i| i.code != "W007")
        );

        // Negative control: regular data table with sibling prose and deleted prose next to math still triggers H001.
        let data_tbl = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
            r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:tbl><w:tr>"#,
            r#"<w:tc><w:p><w:r><w:t>Parameter summary</w:t></w:r></w:p></w:tc>"#,
            r#"<w:tc><w:p><w:del w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>Deprecated note</w:delText></w:r></w:del><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath></w:p></w:tc>"#,
            r#"</w:tr></w:tbl>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_data = DocumentIndex::parse(data_tbl).unwrap();
        let (_acc_data, rep_data) = accept_all_revisions(data_tbl, &idx_data).unwrap();
        assert!(rep_data.hazards.iter().any(|h| h.code == "H001"));

        // Real double space next to inline <m:oMath> after deleting a word still triggers H002,
        // while clean single-space flanking around <m:oMath> after math replace --track does not.
        let inline_math_space = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
            r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Value </w:t></w:r><w:del w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>x</w:delText></w:r></w:del><m:oMath><m:r><m:t>y</m:t></m:r></m:oMath><w:r><w:t xml:space="preserve"> holds.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Before </w:t></w:r><w:del w:id="2" w:author="A" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>word</w:delText></w:r></w:del><w:r><w:t xml:space="preserve"> </w:t></w:r><m:oMath><m:r><m:t>z</m:t></m:r></m:oMath><w:r><w:t>.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_sp = DocumentIndex::parse(inline_math_space).unwrap();
        let (_acc_sp, rep_sp) = accept_all_revisions(inline_math_space, &idx_sp).unwrap();
        let codes_sp: Vec<(String, Option<usize>)> = rep_sp
            .hazards
            .iter()
            .map(|h| (h.code.clone(), h.para_idx))
            .collect();
        assert_eq!(codes_sp, vec![("H002".to_string(), Some(1))]);
    }

    #[test]
    fn merge_deleted_para_breaks_reconciles_single_rpr_and_sectpr_order() {
        // 1. first.rpr_in_ppr_other_children = true + last_p.unmatched_para_del_xml = Some(...)
        // must merge into the existing <w:rPr> rather than emitting a duplicate <w:rPr>
        // or inserting <w:rPr> after <w:sectPr>/<w:pPrChange>.
        let doc_existing_rpr = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:rPr><w:b/><w:del w:id="1" w:author="Alice" w:date="2026-01-01T00:00:00Z"/></w:rPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr><w:pPrChange w:id="9" w:author="Bob" w:date="2026-01-01T00:00:00Z"><w:pPr><w:pStyle w:val="Body"/></w:pPr></w:pPrChange></w:pPr><w:r><w:t xml:space="preserve">First </w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:rPr><w:del w:id="2" w:author="Bob" w:date="2026-01-02T00:00:00Z"/></w:rPr></w:pPr><w:r><w:t>Second</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Third</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx1 = DocumentIndex::parse(doc_existing_rpr).unwrap();
        let (out1, rep1) = accept_revisions(
            doc_existing_rpr,
            &idx1,
            &RevisionFilter {
                ids: Vec::new(),
                author: Some("Alice".to_string()),
            },
        )
        .unwrap();
        verify_well_formed_xml(&out1).unwrap();
        assert_eq!(rep1.para_breaks_merged, 1);
        assert_eq!(out1.matches("<w:rPr>").count(), 1);
        assert_eq!(out1.matches("</w:rPr>").count(), 1);
        assert!(out1.contains("<w:b/>"));
        assert!(out1.contains(r#"<w:del w:id="2" w:author="Bob""#));
        assert!(!out1.contains(r#"w:id="1""#));
        let rpr_end1 = out1.find("</w:rPr>").unwrap();
        let sect_start1 = out1.find("<w:sectPr>").unwrap();
        let ppr_chg_start1 = out1.find("<w:pPrChange").unwrap();
        assert!(rpr_end1 < sect_start1);
        assert!(sect_start1 < ppr_chg_start1);

        // 2. first.rpr_in_ppr_other_children = false + first has <w:sectPr>/<w:pPrChange>
        // + last_p.unmatched_para_del_xml = Some(...) must keep <w:rPr> before <w:sectPr>/<w:pPrChange>.
        let doc_replace_rpr = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Normal"/><w:rPr><w:del w:id="1" w:author="Alice" w:date="2026-01-01T00:00:00Z"/></w:rPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr><w:pPrChange w:id="9" w:author="Bob" w:date="2026-01-01T00:00:00Z"><w:pPr><w:pStyle w:val="Body"/></w:pPr></w:pPrChange></w:pPr><w:r><w:t xml:space="preserve">A </w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:rPr><w:del w:id="2" w:author="Bob" w:date="2026-01-02T00:00:00Z"/></w:rPr></w:pPr><w:r><w:t>B</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>C</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx2 = DocumentIndex::parse(doc_replace_rpr).unwrap();
        let (out2, rep2) = accept_revisions(
            doc_replace_rpr,
            &idx2,
            &RevisionFilter {
                ids: Vec::new(),
                author: Some("Alice".to_string()),
            },
        )
        .unwrap();
        verify_well_formed_xml(&out2).unwrap();
        assert_eq!(rep2.para_breaks_merged, 1);
        assert_eq!(out2.matches("<w:rPr>").count(), 1);
        assert!(out2.contains(r#"<w:del w:id="2" w:author="Bob""#));
        assert!(out2.find("</w:rPr>").unwrap() < out2.find("<w:sectPr>").unwrap());
        assert!(out2.find("</w:sectPr>").unwrap() < out2.find("<w:pPrChange").unwrap());

        // 3. Carried <w:sectPr> from last_p must be inserted before first's <w:pPrChange>.
        let doc_carry_sect = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:rPr><w:b/><w:del w:id="1" w:author="Alice" w:date="2026-01-01T00:00:00Z"/></w:rPr><w:pPrChange w:id="9" w:author="Bob" w:date="2026-01-01T00:00:00Z"><w:pPr><w:pStyle w:val="Body"/></w:pPr></w:pPrChange></w:pPr><w:r><w:t xml:space="preserve">X </w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:rPr><w:del w:id="2" w:author="Bob" w:date="2026-01-02T00:00:00Z"/></w:rPr><w:sectPr><w:pgSz w:w="16838" w:h="11906"/></w:sectPr></w:pPr><w:r><w:t>Y</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Z</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx3 = DocumentIndex::parse(doc_carry_sect).unwrap();
        let (out3, rep3) = accept_revisions(
            doc_carry_sect,
            &idx3,
            &RevisionFilter {
                ids: Vec::new(),
                author: Some("Alice".to_string()),
            },
        )
        .unwrap();
        verify_well_formed_xml(&out3).unwrap();
        assert_eq!(rep3.para_breaks_merged, 1);
        assert_eq!(out3.matches("<w:rPr>").count(), 1);
        assert_eq!(out3.matches("<w:sectPr>").count(), 1);
        assert!(out3.find("</w:rPr>").unwrap() < out3.find("<w:sectPr>").unwrap());
        assert!(out3.find("</w:sectPr>").unwrap() < out3.find("<w:pPrChange").unwrap());
    }

    #[test]
    fn reject_ppr_change_reconciles_rpr_and_sectpr_without_duplicates_or_misordering() {
        // Case A: Outer <w:pPr> has plain <w:rPr> and <w:sectPr>, and <w:pPrChange> snapshot
        // also contains <w:rPr> and <w:sectPr>. Rejecting restores snapshot without duplicates.
        let doc_plain_tails = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr>"#,
            r#"<w:pStyle w:val="Heading1"/>"#,
            r#"<w:rPr><w:b/></w:rPr>"#,
            r#"<w:sectPr><w:pgSz w:w="16838" w:h="11906"/></w:sectPr>"#,
            r#"<w:pPrChange w:id="1" w:author="Bob" w:date="2026-12-01T00:00:00Z"><w:pPr><w:pStyle w:val="Normal"/><w:rPr><w:i/></w:rPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr></w:pPrChange>"#,
            r#"</w:pPr><w:r><w:t>Para A</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_a = DocumentIndex::parse(doc_plain_tails).unwrap();
        let (out_a, rep_a) = reject_all_revisions(doc_plain_tails, &idx_a).unwrap();
        verify_well_formed_xml(&out_a).unwrap();
        assert_eq!(rep_a.prop_changes_removed, 1);
        assert_eq!(out_a.matches("<w:rPr>").count(), 1);
        assert_eq!(out_a.matches("<w:sectPr>").count(), 1);
        assert!(out_a.contains(r#"<w:pStyle w:val="Normal"/>"#));
        assert!(out_a.contains("<w:rPr><w:i/></w:rPr>"));
        assert!(!out_a.contains("<w:b/>"));
        assert!(out_a.contains(r#"<w:pgSz w:w="11906" w:h="16838"/>"#));
        assert!(!out_a.contains(r#"w:w="16838""#));
        assert!(out_a.find("<w:pStyle").unwrap() < out_a.find("<w:rPr>").unwrap());
        assert!(out_a.find("</w:rPr>").unwrap() < out_a.find("<w:sectPr>").unwrap());

        // Case B: Outer <w:pPr> has NO base children, <w:rPr> with Alice's <w:ins/>, and NO <w:sectPr>,
        // while Bob's <w:pPrChange> snapshot has <w:pStyle>, <w:rPr>, and <w:sectPr>.
        // Selective reject of Bob must preserve Alice's <w:rPr><w:ins/></w:rPr> and place snapshot <w:sectPr> AFTER </w:rPr>.
        let doc_nested_ins_and_snap_sect = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr>"#,
            r#"<w:rPr><w:ins w:id="4" w:author="Alice" w:date="2026-12-01T00:00:00Z"/></w:rPr>"#,
            r#"<w:pPrChange w:id="1" w:author="Bob" w:date="2026-12-01T00:00:00Z"><w:pPr><w:pStyle w:val="Normal"/><w:rPr><w:i/></w:rPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr></w:pPrChange>"#,
            r#"</w:pPr><w:r><w:t>Para B</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_b = DocumentIndex::parse(doc_nested_ins_and_snap_sect).unwrap();
        let (out_b, rep_b) = reject_revisions(
            doc_nested_ins_and_snap_sect,
            &idx_b,
            &RevisionFilter {
                ids: Vec::new(),
                author: Some("Bob".to_string()),
            },
            false,
        )
        .unwrap();
        verify_well_formed_xml(&out_b).unwrap();
        assert_eq!(rep_b.prop_changes_removed, 1);
        assert_eq!(out_b.matches("<w:rPr>").count(), 1);
        assert_eq!(out_b.matches("<w:sectPr>").count(), 1);
        assert!(out_b.contains(r#"<w:pStyle w:val="Normal"/>"#));
        assert!(out_b.contains(r#"<w:ins w:id="4" w:author="Alice""#));
        assert!(!out_b.contains("<w:i/>"));
        assert!(out_b.find("<w:pStyle").unwrap() < out_b.find("<w:rPr>").unwrap());
        assert!(out_b.find("</w:rPr>").unwrap() < out_b.find("<w:sectPr>").unwrap());

        // Case C: Outer <w:pPr> has nested <w:rPrChange> and <w:sectPrChange>, and <w:pPrChange>
        // snapshot also carries <w:rPr> and <w:sectPr>. Reject all restores inner changes with single tails.
        let doc_nested_changes = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr>"#,
            r#"<w:pStyle w:val="Heading1"/>"#,
            r#"<w:rPr><w:b/><w:rPrChange w:id="2" w:author="Bob" w:date="2026-12-01T00:00:00Z"><w:rPr><w:u/></w:rPr></w:rPrChange></w:rPr>"#,
            r#"<w:sectPr><w:pgSz w:w="16838" w:h="11906"/><w:sectPrChange w:id="3" w:author="Bob" w:date="2026-12-01T00:00:00Z"><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:sectPrChange></w:sectPr>"#,
            r#"<w:pPrChange w:id="1" w:author="Bob" w:date="2026-12-01T00:00:00Z"><w:pPr><w:pStyle w:val="Normal"/><w:rPr><w:i/></w:rPr><w:sectPr><w:pgSz w:w="9999" w:h="9999"/></w:sectPr></w:pPr></w:pPrChange>"#,
            r#"</w:pPr><w:r><w:t>Para C</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_c = DocumentIndex::parse(doc_nested_changes).unwrap();
        let (out_c, rep_c) = reject_all_revisions(doc_nested_changes, &idx_c).unwrap();
        verify_well_formed_xml(&out_c).unwrap();
        assert_eq!(rep_c.prop_changes_removed, 3);
        assert_eq!(out_c.matches("<w:rPr>").count(), 1);
        assert_eq!(out_c.matches("<w:sectPr>").count(), 1);
        assert!(out_c.contains(r#"<w:pStyle w:val="Normal"/>"#));
        assert!(out_c.contains("<w:rPr><w:u/></w:rPr>"));
        assert!(!out_c.contains("<w:i/>"));
        assert!(out_c.contains(r#"<w:pgSz w:w="11906" w:h="16838"/>"#));
        assert!(!out_c.contains(r#"w:w="9999""#));
        assert!(out_c.find("<w:pStyle").unwrap() < out_c.find("<w:rPr>").unwrap());
        assert!(out_c.find("</w:rPr>").unwrap() < out_c.find("<w:sectPr>").unwrap());

        // Case D: Outer <w:pPr> has empty base (starts directly with <w:rPr>) and plain <w:sectPr>,
        // while snapshot has <w:pStyle>, <w:rPr>, and <w:sectPr>. Empty base_span must not drop <w:pStyle>.
        let doc_empty_outer_base = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr>"#,
            r#"<w:rPr><w:b/></w:rPr>"#,
            r#"<w:sectPr><w:pgSz w:w="16838" w:h="11906"/></w:sectPr>"#,
            r#"<w:pPrChange w:id="1" w:author="Bob" w:date="2026-12-01T00:00:00Z"><w:pPr><w:pStyle w:val="Normal"/><w:rPr><w:i/></w:rPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:pPr></w:pPrChange>"#,
            r#"</w:pPr><w:r><w:t>Para D</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx_d = DocumentIndex::parse(doc_empty_outer_base).unwrap();
        let (out_d, rep_d) = reject_all_revisions(doc_empty_outer_base, &idx_d).unwrap();
        verify_well_formed_xml(&out_d).unwrap();
        assert_eq!(rep_d.prop_changes_removed, 1);
        assert_eq!(out_d.matches("<w:rPr>").count(), 1);
        assert_eq!(out_d.matches("<w:sectPr>").count(), 1);
        assert!(out_d.contains(r#"<w:pStyle w:val="Normal"/>"#));
        assert!(out_d.contains("<w:rPr><w:i/></w:rPr>"));
        assert!(out_d.contains(r#"<w:pgSz w:w="11906" w:h="16838"/>"#));
        assert!(out_d.find("<w:pStyle").unwrap() < out_d.find("<w:rPr>").unwrap());
        assert!(out_d.find("</w:rPr>").unwrap() < out_d.find("<w:sectPr>").unwrap());
    }
}
