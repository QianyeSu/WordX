use std::collections::{HashMap, HashSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, ParagraphSpan, PatchSet, escape_xml_attr, escape_xml_text,
    extract_editable_clusters_with_context, space_preserve_attr, verify_well_formed_xml,
};

use crate::ReviewError;
use crate::edit::{ParaSelector, resolve_paragraph};

const COMMENTS_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments";
const COMMENTS_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml";
const COMMENTS_EXT_REL_TYPE: &str =
    "http://schemas.microsoft.com/office/2011/relationships/commentsExtended";
const COMMENTS_EXT_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.commentsExtended+xml";
const COMMENTS_IDS_REL_TYPE: &str =
    "http://schemas.microsoft.com/office/2016/09/relationships/commentsIds";
const COMMENTS_IDS_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.commentsIds+xml";

/// A single reviewer comment parsed from `word/comments.xml` (optionally enriched
/// with anchored text range and paragraph index from `word/document.xml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommentItem {
    pub id: String,
    pub author: String,
    pub date: String,
    pub initials: String,
    pub text: String,
    #[serde(default)]
    pub para_idx: Option<usize>,
    #[serde(default)]
    pub anchored_text: Option<String>,
    #[serde(default)]
    pub para_id: Option<String>,
    #[serde(default)]
    pub resolved: bool,
    #[serde(default)]
    pub parent_id: Option<String>,
}

/// Output returned after inserting a comment or reply across OOXML comment parts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddCommentResult {
    pub comment_id: u64,
    pub para_idx: usize,
    pub para_id_hex: String,
    pub durable_id_hex: String,
    pub anchored_text: String,
    pub updated_doc_xml: String,
    pub updated_comments_xml: String,
    pub updated_comments_ext_xml: Option<String>,
    pub updated_comments_ids_xml: Option<String>,
}

/// Reusable allocation state for coalescing multiple comment additions without
/// re-scanning sidecar XML parts or `DocumentIndex` paragraphs on every call.
#[derive(Debug, Default, Clone)]
pub struct CommentAllocState {
    pub next_comment_id: u64,
    pub used_hex: HashSet<String>,
    pub para_id_by_comment_id: std::collections::HashMap<String, Option<String>>,
}

impl CommentAllocState {
    /// Initializes allocation state from a parsed [`DocumentIndex`] and optional existing
    /// comment sidecar XML parts.
    pub fn from_parts(
        index: &DocumentIndex,
        existing_comments_xml: Option<&str>,
        existing_comments_ext_xml: Option<&str>,
        existing_comments_ids_xml: Option<&str>,
        existing_comments_extensible_xml: Option<&str>,
    ) -> Result<Self, ReviewError> {
        let existing_comments = match existing_comments_xml {
            Some(cxml) => parse_comments(cxml)?,
            None => Vec::new(),
        };
        let max_comment_id = existing_comments
            .iter()
            .filter_map(|c| c.id.parse::<u64>().ok())
            .max()
            .unwrap_or(0)
            .max(
                index
                    .comment_refs
                    .iter()
                    .filter_map(|c| c.id.parse::<u64>().ok())
                    .max()
                    .unwrap_or(0),
            );
        let mut used_hex: HashSet<String> = existing_comments
            .iter()
            .filter_map(|c| c.para_id.as_ref().map(|s| s.to_ascii_uppercase()))
            .collect();
        let mut para_id_by_comment_id =
            std::collections::HashMap::with_capacity(existing_comments.len());
        for c in existing_comments {
            para_id_by_comment_id.insert(c.id, c.para_id);
        }
        for p in &index.paragraphs {
            if let Some(ref pid) = p.para_id {
                used_hex.insert(pid.to_ascii_uppercase());
            }
        }
        if let Some(ext_xml) = existing_comments_ext_xml {
            collect_hex_ids(ext_xml, &mut used_hex);
        }
        if let Some(ids_xml) = existing_comments_ids_xml {
            collect_hex_ids(ids_xml, &mut used_hex);
        }
        if let Some(extensible_xml) = existing_comments_extensible_xml {
            collect_hex_ids(extensible_xml, &mut used_hex);
        }
        Ok(Self {
            next_comment_id: max_comment_id + 1,
            used_hex,
            para_id_by_comment_id,
        })
    }
}

/// Output returned by [`add_comment_into_patches`] containing updated comment sidecar XML
/// payloads while document marker mutations are appended into a caller-supplied [`PatchSet`].
#[derive(Debug, Clone)]
pub struct AddCommentPatchResult {
    pub comment_id: u64,
    pub para_idx: usize,
    pub end_para_idx: Option<usize>,
    pub para_id_hex: String,
    pub durable_id_hex: String,
    pub anchored_text: String,
    pub updated_comments_xml: String,
    pub updated_comments_ext_xml: Option<String>,
    pub updated_comments_ids_xml: Option<String>,
    pub updated_comments_extensible_xml: Option<String>,
}

/// Output returned after selectively deleting a comment (and optionally descendant replies).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteCommentResult {
    pub deleted_ids: Vec<String>,
    pub reparented_ids: Vec<String>,
    pub removed_doc_markers: usize,
    pub updated_doc_xml: String,
    pub updated_comments_xml: String,
    pub updated_comments_ext_xml: Option<String>,
    pub updated_comments_ids_xml: Option<String>,
}

/// Output format for Response-to-Reviewers comment exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommentExportFormat {
    Md,
    Csv,
    Json,
}

impl Default for CommentExportFormat {
    fn default() -> Self {
        Self::Md
    }
}

/// Parses `"md"`, `"csv"`, or `"json"` (case-insensitive) into `CommentExportFormat`.
pub fn parse_comment_export_format(raw: &str) -> Result<CommentExportFormat, ReviewError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "md" | "markdown" => Ok(CommentExportFormat::Md),
        "csv" => Ok(CommentExportFormat::Csv),
        "json" => Ok(CommentExportFormat::Json),
        other => Err(ReviewError::Edit(format!(
            "unknown comment export format '{other}' (expected md|csv|json)"
        ))),
    }
}

/// Options controlling threaded comment filtering and export formatting.
#[derive(Debug, Clone)]
pub struct CommentExportOptions {
    pub format: CommentExportFormat,
    pub include_resolved: bool,
    pub author: Option<String>,
}

impl Default for CommentExportOptions {
    fn default() -> Self {
        Self {
            format: CommentExportFormat::Md,
            include_resolved: true,
            author: None,
        }
    }
}

/// A single reply grouped under a root `CommentThread`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentReplyItem {
    pub id: String,
    pub author: String,
    pub date: String,
    pub initials: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub para_id: Option<String>,
    pub resolved: bool,
    pub parent_id: String,
}

/// A root reviewer comment thread grouped with its nested replies and anchored body text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentThread {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub para_idx: Option<usize>,
    pub location: String,
    pub author: String,
    pub date: String,
    pub initials: String,
    pub anchored_text: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub para_id: Option<String>,
    pub resolved: bool,
    #[serde(default)]
    pub replies: Vec<CommentReplyItem>,
}

/// Result returned by `export_comments_threads`, containing grouped threads and formatted text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentExportReport {
    pub format: CommentExportFormat,
    pub total_threads: usize,
    pub total_comments: usize,
    pub resolved_threads: usize,
    pub unresolved_threads: usize,
    pub threads: Vec<CommentThread>,
    pub rendered: String,
}

/// Parses `word/comments.xml` into structured comments, decoding XML entities and
/// ignoring deleted (`<w:del>`, `<w:moveFrom>`) and `<mc:Fallback>` content.
pub fn parse_comments(comments_xml: &str) -> Result<Vec<CommentItem>, ReviewError> {
    let mut reader = Reader::from_str(comments_xml);
    reader.config_mut().trim_text(false);

    let mut out = Vec::new();
    let mut current: Option<CommentItem> = None;
    let mut in_text = false;
    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;

    let parse_comment_attrs = |e: &quick_xml::events::BytesStart<'_>| -> CommentItem {
        let mut item = CommentItem {
            id: String::new(),
            author: String::new(),
            date: String::new(),
            initials: String::new(),
            text: String::new(),
            para_idx: None,
            anchored_text: None,
            para_id: None,
            resolved: false,
            parent_id: None,
        };
        for attr in e.attributes().flatten() {
            let k = attr.key.as_ref();
            let v = wordx_span::decode_attr_lossy(&attr);
            match k {
                "w:id" => item.id = v,
                "w:author" => item.author = v,
                "w:date" => item.date = v,
                "w:initials" => item.initials = v,
                _ => {}
            }
        }
        item
    };

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                let qname = e.name();
                let qn = qname.as_ref();
                if qn == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if matches!(qn, "w:del" | "w:moveFrom") {
                    del_depth += 1;
                    continue;
                }
                if del_depth > 0 {
                    continue;
                }
                match qn {
                    "w:comment" => {
                        current = Some(parse_comment_attrs(e));
                    }
                    "w:t" => in_text = true,
                    "w:p" => {
                        if let Some(c) = current.as_mut() {
                            for attr in e.attributes().flatten() {
                                if (attr.key.as_ref() == "w14:paraId"
                                    || attr.key.local_name().as_ref() == "paraId")
                                    && c.para_id.is_none()
                                {
                                    c.para_id = Some(wordx_span::decode_attr_lossy(&attr));
                                }
                            }
                            if !c.text.is_empty() && !c.text.ends_with('\n') {
                                c.text.push('\n');
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 || del_depth > 0 {
                    continue;
                }
                let qname = e.name();
                let qn = qname.as_ref();
                if qn == "w:comment" && current.is_none() {
                    out.push(parse_comment_attrs(e));
                } else if matches!(qn, "w:br" | "w:cr") {
                    if let Some(c) = current.as_mut() {
                        c.text.push('\n');
                    }
                } else if qn == "w:p"
                    && let Some(c) = current.as_mut()
                {
                    for attr in e.attributes().flatten() {
                        if (attr.key.as_ref() == "w14:paraId"
                            || attr.key.local_name().as_ref() == "paraId")
                            && c.para_id.is_none()
                        {
                            c.para_id = Some(wordx_span::decode_attr_lossy(&attr));
                        }
                    }
                }
            }
            Ok(Event::Text(ref e)) if in_text && fallback_depth == 0 && del_depth == 0 => {
                if let Some(c) = current.as_mut() {
                    c.text.push_str(&e.xml10_content());
                }
            }
            Ok(Event::GeneralRef(ref e)) if in_text && fallback_depth == 0 && del_depth == 0 => {
                if let Some(c) = current.as_mut()
                    && let Ok(t) = wordx_span::decode_general_ref(e)
                {
                    c.text.push_str(&t);
                }
            }
            Ok(Event::End(ref e)) => {
                let qname = e.name();
                let qn = qname.as_ref();
                if qn == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if matches!(qn, "w:del" | "w:moveFrom") {
                    del_depth = del_depth.saturating_sub(1);
                    continue;
                }
                if del_depth > 0 {
                    continue;
                }
                match qn {
                    "w:t" => in_text = false,
                    "w:comment" => {
                        if let Some(mut item) = current.take() {
                            item.text = item.text.trim().to_string();
                            out.push(item);
                        }
                    }
                    _ => {}
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    Ok(out)
}

/// Parses `word/comments.xml`, enriches anchor positions/text from `word/document.xml`, and
/// optionally joins `word/commentsExtended.xml` by `w15:paraId` against `w14:paraId` to populate
/// `resolved` (`w15:done="1"`) and `parent_id` (`w15:paraIdParent` resolved to parent comment ID).
pub fn parse_comments_full(
    comments_xml: &str,
    doc_xml: &str,
    comments_ext_xml: Option<&str>,
) -> Result<Vec<CommentItem>, ReviewError> {
    let mut items = parse_comments(comments_xml)?;
    let anchors = scan_comment_anchors(doc_xml)?;
    for item in &mut items {
        if let Some((para_idx, txt)) = anchors.ranges.get(&item.id) {
            item.para_idx = Some(*para_idx);
            item.anchored_text = Some(txt.clone());
        } else if let Some(para_idx) = anchors
            .ref_paras
            .get(&item.id)
            .or_else(|| anchors.unclosed_range_paras.get(&item.id))
        {
            item.para_idx = Some(*para_idx);
        }
    }

    if let Some(ext_xml) = comments_ext_xml {
        let ext_map = parse_comments_ext_map(ext_xml)?;
        let para_to_id: HashMap<String, String> = items
            .iter()
            .filter_map(|c| {
                c.para_id
                    .as_ref()
                    .map(|pid| (pid.to_ascii_uppercase(), c.id.clone()))
            })
            .collect();
        for item in &mut items {
            if let Some(ref pid) = item.para_id
                && let Some((done, parent_pid)) = ext_map.get(&pid.to_ascii_uppercase())
            {
                item.resolved = *done;
                item.parent_id = parent_pid
                    .as_ref()
                    .and_then(|pp| para_to_id.get(pp).cloned());
            }
        }
    }

    Ok(items)
}

fn escape_md_table_cell(raw: &str) -> String {
    raw.replace('\r', "")
        .replace('\n', "<br>")
        .replace('|', "\\|")
}

fn escape_csv_formula_neutral(raw: &str) -> String {
    let clean = raw.replace('\r', "");
    let needs_neutralize = clean.starts_with(['=', '+', '-', '@', '\t']);
    let value = if needs_neutralize {
        format!("'{clean}")
    } else {
        clean
    };
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value
    }
}

fn render_comment_threads_markdown(threads: &[CommentThread]) -> String {
    if threads.is_empty() {
        return "# Reviewer Comments\n\nNo matching comments found.\n".to_string();
    }

    let resolved = threads.iter().filter(|t| t.resolved).count();
    let unresolved = threads.len() - resolved;

    let mut out = String::from("# Reviewer Comments\n\n");
    out.push_str(&format!(
        "- Threads: **{}** (Open: **{}**, Resolved: **{}**)\n\n",
        threads.len(),
        unresolved,
        resolved
    ));
    out.push_str("| ID | Location | Reviewer | Status | Anchored Quote | Comment | Replies |\n");
    out.push_str("| --- | --- | --- | --- | --- | --- | --- |\n");

    for t in threads {
        let status = if t.resolved { "Resolved" } else { "Open" };
        let replies_cell = if t.replies.is_empty() {
            "0".to_string()
        } else {
            let joined: Vec<String> = t
                .replies
                .iter()
                .map(|r| format!("[#{} {}] {}", r.id, r.author, r.text))
                .collect();
            format!("{} ({})", t.replies.len(), joined.join("; "))
        };
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} |\n",
            escape_md_table_cell(&t.id),
            escape_md_table_cell(&t.location),
            escape_md_table_cell(&t.author),
            status,
            escape_md_table_cell(&t.anchored_text),
            escape_md_table_cell(&t.text),
            escape_md_table_cell(&replies_cell),
        ));
    }

    for t in threads {
        let status = if t.resolved { "Resolved" } else { "Open" };
        out.push_str(&format!(
            "\n### Comment #{} ({} — {}, {})\n\n",
            t.id, t.location, t.author, status
        ));
        if !t.date.is_empty() {
            out.push_str(&format!("- **Date:** {}\n", t.date));
        }
        if !t.anchored_text.is_empty() {
            out.push_str(&format!(
                "- **Anchored Text:** > {}\n",
                t.anchored_text.replace('\n', "\n  > ")
            ));
        }
        out.push_str(&format!("- **Comment:** {}\n", t.text));
        if !t.replies.is_empty() {
            out.push_str("- **Replies:**\n");
            for r in &t.replies {
                let date_part = if r.date.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", r.date)
                };
                out.push_str(&format!(
                    "  - **{}** [#{}]{}: {}\n",
                    r.author, r.id, date_part, r.text
                ));
            }
        }
    }

    out
}

fn render_comment_threads_csv(threads: &[CommentThread]) -> String {
    let mut lines = Vec::with_capacity(threads.len() + 1);
    lines.push(
        "thread_id,location,para_idx,reviewer,date,status,anchored_text,comment,reply_count,replies"
            .to_string(),
    );
    for t in threads {
        let para_idx_str = t.para_idx.map(|p| p.to_string()).unwrap_or_default();
        let status = if t.resolved { "resolved" } else { "open" };
        let replies_joined = t
            .replies
            .iter()
            .map(|r| format!("[#{} {} {}] {}", r.id, r.author, r.date, r.text))
            .collect::<Vec<_>>()
            .join("\n");
        let row = [
            escape_csv_formula_neutral(&t.id),
            escape_csv_formula_neutral(&t.location),
            escape_csv_formula_neutral(&para_idx_str),
            escape_csv_formula_neutral(&t.author),
            escape_csv_formula_neutral(&t.date),
            escape_csv_formula_neutral(status),
            escape_csv_formula_neutral(&t.anchored_text),
            escape_csv_formula_neutral(&t.text),
            t.replies.len().to_string(),
            escape_csv_formula_neutral(&replies_joined),
        ]
        .join(",");
        lines.push(row);
    }
    lines.join("\n")
}

fn push_json_escaped(out: &mut String, raw: &str) {
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str(r#"\""#),
            '\\' => out.push_str(r#"\\"#),
            '\n' => out.push_str(r#"\n"#),
            '\r' => out.push_str(r#"\r"#),
            '\t' => out.push_str(r#"\t"#),
            '\x08' => out.push_str(r#"\b"#),
            '\x0c' => out.push_str(r#"\f"#),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!(r#"\u{:04x}"#, c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_json_kv_str(out: &mut String, indent: &str, key: &str, val: &str, comma: bool) {
    out.push_str(indent);
    push_json_escaped(out, key);
    out.push_str(": ");
    push_json_escaped(out, val);
    if comma {
        out.push(',');
    }
    out.push('\n');
}

fn render_comment_threads_json(threads: &[CommentThread]) -> String {
    if threads.is_empty() {
        return "[]".to_string();
    }
    let mut out = String::from("[\n");
    for (ti, t) in threads.iter().enumerate() {
        out.push_str("  {\n");
        push_json_kv_str(&mut out, "    ", "id", &t.id, true);
        if let Some(p) = t.para_idx {
            out.push_str(&format!("    \"para_idx\": {p},\n"));
        }
        push_json_kv_str(&mut out, "    ", "location", &t.location, true);
        push_json_kv_str(&mut out, "    ", "author", &t.author, true);
        push_json_kv_str(&mut out, "    ", "date", &t.date, true);
        push_json_kv_str(&mut out, "    ", "initials", &t.initials, true);
        push_json_kv_str(&mut out, "    ", "anchored_text", &t.anchored_text, true);
        push_json_kv_str(&mut out, "    ", "text", &t.text, true);
        if let Some(ref pid) = t.para_id {
            push_json_kv_str(&mut out, "    ", "para_id", pid, true);
        }
        out.push_str(&format!("    \"resolved\": {},\n", t.resolved));
        if t.replies.is_empty() {
            out.push_str("    \"replies\": []\n");
        } else {
            out.push_str("    \"replies\": [\n");
            for (ri, r) in t.replies.iter().enumerate() {
                out.push_str("      {\n");
                push_json_kv_str(&mut out, "        ", "id", &r.id, true);
                push_json_kv_str(&mut out, "        ", "author", &r.author, true);
                push_json_kv_str(&mut out, "        ", "date", &r.date, true);
                push_json_kv_str(&mut out, "        ", "initials", &r.initials, true);
                push_json_kv_str(&mut out, "        ", "text", &r.text, true);
                if let Some(ref rpid) = r.para_id {
                    push_json_kv_str(&mut out, "        ", "para_id", rpid, true);
                }
                out.push_str(&format!("        \"resolved\": {},\n", r.resolved));
                push_json_kv_str(&mut out, "        ", "parent_id", &r.parent_id, false);
                out.push_str("      }");
                if ri + 1 < t.replies.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str("    ]\n");
        }
        out.push_str("  }");
        if ti + 1 < threads.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push(']');
    out
}

/// Groups reviewer comments and nested replies into root threads with anchored body text,
/// applies optional `include_resolved` and `author` filters, and renders Markdown/CSV/JSON
/// for Response-to-Reviewers workflows.
pub fn export_comments_threads(
    doc_xml: &str,
    comments_xml: Option<&str>,
    comments_ext_xml: Option<&str>,
    opts: &CommentExportOptions,
) -> Result<CommentExportReport, ReviewError> {
    let items = match comments_xml {
        Some(cxml) if !cxml.trim().is_empty() => {
            parse_comments_full(cxml, doc_xml, comments_ext_xml)?
        }
        _ => Vec::new(),
    };

    let by_id: HashMap<&str, &CommentItem> = items.iter().map(|c| (c.id.as_str(), c)).collect();

    // Resolve each item's root thread ID (handling multi-hop reply chains and cycles safely).
    let resolve_root_id = |start_id: &str| -> String {
        let mut cur = start_id;
        let mut visited = HashSet::new();
        visited.insert(cur);
        while let Some(item) = by_id.get(cur) {
            if let Some(ref pid) = item.parent_id
                && by_id.contains_key(pid.as_str())
                && visited.insert(pid.as_str())
            {
                cur = pid.as_str();
                continue;
            }
            break;
        }
        cur.to_string()
    };

    let mut thread_order: Vec<String> = Vec::new();
    let mut threads_map: HashMap<String, CommentThread> = HashMap::new();

    for item in &items {
        let root_id = resolve_root_id(&item.id);
        if root_id == item.id {
            let location = item
                .para_idx
                .map(|p| format!("p{p}"))
                .unwrap_or_else(|| "doc".to_string());
            thread_order.push(item.id.clone());
            threads_map.insert(
                item.id.clone(),
                CommentThread {
                    id: item.id.clone(),
                    para_idx: item.para_idx,
                    location,
                    author: item.author.clone(),
                    date: item.date.clone(),
                    initials: item.initials.clone(),
                    anchored_text: item.anchored_text.clone().unwrap_or_default(),
                    text: item.text.clone(),
                    para_id: item.para_id.clone(),
                    resolved: item.resolved,
                    replies: Vec::new(),
                },
            );
        }
    }

    for item in &items {
        let root_id = resolve_root_id(&item.id);
        if root_id != item.id
            && let Some(thread) = threads_map.get_mut(&root_id)
        {
            thread.replies.push(CommentReplyItem {
                id: item.id.clone(),
                author: item.author.clone(),
                date: item.date.clone(),
                initials: item.initials.clone(),
                text: item.text.clone(),
                para_id: item.para_id.clone(),
                resolved: item.resolved,
                parent_id: item.parent_id.clone().unwrap_or_else(|| root_id.clone()),
            });
        }
    }

    let mut threads: Vec<CommentThread> = thread_order
        .into_iter()
        .filter_map(|id| threads_map.remove(&id))
        .collect();

    if !opts.include_resolved {
        threads.retain(|t| !t.resolved);
    }
    if let Some(ref raw_author) = opts.author {
        let needle = raw_author.trim();
        if !needle.is_empty() {
            threads.retain(|t| {
                t.author.trim().eq_ignore_ascii_case(needle)
                    || t.replies
                        .iter()
                        .any(|r| r.author.trim().eq_ignore_ascii_case(needle))
            });
        }
    }

    let total_threads = threads.len();
    let total_comments: usize = threads.iter().map(|t| 1 + t.replies.len()).sum();
    let resolved_threads = threads.iter().filter(|t| t.resolved).count();
    let unresolved_threads = total_threads - resolved_threads;

    let rendered = match opts.format {
        CommentExportFormat::Md => render_comment_threads_markdown(&threads),
        CommentExportFormat::Csv => render_comment_threads_csv(&threads),
        CommentExportFormat::Json => render_comment_threads_json(&threads),
    };

    Ok(CommentExportReport {
        format: opts.format,
        total_threads,
        total_comments,
        resolved_threads,
        unresolved_threads,
        threads,
        rendered,
    })
}

/// Maps uppercased `w15:paraId` -> `(done, Option<uppercased w15:paraIdParent>)`.
fn parse_comments_ext_map(
    ext_xml: &str,
) -> Result<HashMap<String, (bool, Option<String>)>, ReviewError> {
    let mut reader = Reader::from_str(ext_xml);
    reader.config_mut().trim_text(false);
    let mut map = HashMap::new();
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e))
                if e.local_name().as_ref() == "commentEx" =>
            {
                let mut para_id: Option<String> = None;
                let mut parent_id: Option<String> = None;
                let mut done = false;
                for attr in e.attributes().flatten() {
                    let lname = attr.key.local_name();
                    let val = attr
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| attr.value.to_string());
                    match lname.as_ref() {
                        "paraId" => para_id = Some(val.to_ascii_uppercase()),
                        "paraIdParent" => {
                            let clean = val.trim();
                            if !clean.is_empty() {
                                parent_id = Some(clean.to_ascii_uppercase());
                            }
                        }
                        "done" => {
                            done = val.trim() == "1" || val.trim().eq_ignore_ascii_case("true")
                        }
                        _ => {}
                    }
                }
                if let Some(pid) = para_id {
                    map.insert(pid, (done, parent_id));
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }
    Ok(map)
}

struct CommentAnchorsScan {
    ranges: HashMap<String, (usize, String)>,
    ref_paras: HashMap<String, usize>,
    unclosed_range_paras: HashMap<String, usize>,
}

fn scan_comment_anchors(doc_xml: &str) -> Result<CommentAnchorsScan, ReviewError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    let mut ranges: HashMap<String, (usize, String)> = HashMap::new();
    let mut ref_paras: HashMap<String, usize> = HashMap::new();
    let mut active_ranges: Vec<(String, usize, String)> = Vec::new();
    let mut next_para_idx = 0usize;
    let mut para_stack: Vec<usize> = Vec::new();
    let mut del_depth = 0usize;
    let mut in_text = false;
    let mut fallback_depth = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                let name = e.name();
                let qn = name.as_ref();
                if qn == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn {
                    "w:p" => {
                        let idx = next_para_idx;
                        next_para_idx += 1;
                        para_stack.push(idx);
                    }
                    "w:del" | "w:moveFrom" => del_depth += 1,
                    "w:t" if del_depth == 0 => in_text = true,
                    "w:commentRangeStart" if del_depth == 0 => {
                        if let Some(id) = wordx_span::attr_value_lossy(e, "w:id") {
                            let p_idx = para_stack.last().copied().unwrap_or(0);
                            active_ranges.push((id, p_idx, String::new()));
                        }
                    }
                    "w:commentRangeEnd" if del_depth == 0 => {
                        if let Some(id) = wordx_span::attr_value_lossy(e, "w:id")
                            && let Some(pos) = active_ranges.iter().position(|r| r.0 == id)
                        {
                            let (_, p_idx, txt) = active_ranges.remove(pos);
                            ranges.insert(id, (p_idx, txt));
                        }
                    }
                    "w:commentReference" if del_depth == 0 => {
                        if let Some(id) = wordx_span::attr_value_lossy(e, "w:id")
                            && let Some(&p_idx) = para_stack.last()
                        {
                            ref_paras.entry(id).or_insert(p_idx);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    "w:p" => next_para_idx += 1,
                    "w:commentRangeStart" if del_depth == 0 => {
                        if let Some(id) = wordx_span::attr_value_lossy(e, "w:id") {
                            let p_idx = para_stack.last().copied().unwrap_or(0);
                            active_ranges.push((id, p_idx, String::new()));
                        }
                    }
                    "w:commentRangeEnd" if del_depth == 0 => {
                        if let Some(id) = wordx_span::attr_value_lossy(e, "w:id")
                            && let Some(pos) = active_ranges.iter().position(|r| r.0 == id)
                        {
                            let (_, p_idx, txt) = active_ranges.remove(pos);
                            ranges.insert(id, (p_idx, txt));
                        }
                    }
                    "w:commentReference" if del_depth == 0 => {
                        if let Some(id) = wordx_span::attr_value_lossy(e, "w:id")
                            && let Some(&p_idx) = para_stack.last()
                        {
                            ref_paras.entry(id).or_insert(p_idx);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(ref e)) if in_text && del_depth == 0 && fallback_depth == 0 => {
                if !active_ranges.is_empty() {
                    let t = e.xml10_content();
                    for (_, _, buf) in &mut active_ranges {
                        buf.push_str(&t);
                    }
                }
            }
            Ok(Event::GeneralRef(ref e)) if in_text && del_depth == 0 && fallback_depth == 0 => {
                if !active_ranges.is_empty()
                    && let Ok(t) = wordx_span::decode_general_ref(e)
                {
                    for (_, _, buf) in &mut active_ranges {
                        buf.push_str(&t);
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                let name = e.name();
                let qn = name.as_ref();
                if qn == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn {
                    "w:p" => {
                        para_stack.pop();
                    }
                    "w:del" | "w:moveFrom" => del_depth = del_depth.saturating_sub(1),
                    "w:t" => in_text = false,
                    _ => {}
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    let mut unclosed_range_paras = HashMap::new();
    for (id, p_idx, _) in active_ranges {
        unclosed_range_paras.entry(id).or_insert(p_idx);
    }

    Ok(CommentAnchorsScan {
        ranges,
        ref_paras,
        unclosed_range_paras,
    })
}

#[cfg(test)]
fn extract_comment_anchors(doc_xml: &str) -> Result<HashMap<String, (usize, String)>, ReviewError> {
    Ok(scan_comment_anchors(doc_xml)?.ranges)
}

fn textbox_container_for_para(index: &DocumentIndex, para_idx: usize) -> Option<usize> {
    index
        .textboxes
        .iter()
        .find(|tb| tb.paragraphs.iter().any(|tp| tp.para_idx == Some(para_idx)))
        .map(|tb| tb.index)
}

fn validate_same_comment_story(
    index: &DocumentIndex,
    start: &ParagraphSpan,
    end: &ParagraphSpan,
) -> Result<(), ReviewError> {
    let encloses = (start.span.start <= end.span.start && end.span.end <= start.span.end)
        || (end.span.start <= start.span.start && start.span.end <= end.span.end);
    if start.in_textbox != end.in_textbox || encloses {
        return Err(ReviewError::Edit(format!(
            "comment range p{}..p{} cannot span across document body and textbox stories",
            start.index, end.index
        )));
    }
    if start.in_textbox {
        let start_tb = textbox_container_for_para(index, start.index);
        let end_tb = textbox_container_for_para(index, end.index);
        if start_tb.is_none() || start_tb != end_tb {
            return Err(ReviewError::Edit(format!(
                "comment range p{}..p{} cannot span across different textbox stories",
                start.index, end.index
            )));
        }
    }
    Ok(())
}

/// Appends comment range/reference patches into `patches` without reparsing `doc_xml`,
/// advancing `alloc_state` and `next_rev_id`, and returns updated comment sidecar XML strings.
#[allow(clippy::too_many_arguments)]
pub fn add_comment_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    existing_comments_xml: Option<&str>,
    existing_comments_ext_xml: Option<&str>,
    existing_comments_ids_xml: Option<&str>,
    existing_comments_extensible_xml: Option<&str>,
    selector: &ParaSelector,
    end_selector: Option<&ParaSelector>,
    target_text: Option<&str>,
    comment_text: &str,
    author: &str,
    initials: Option<&str>,
    reply_to_id: Option<&str>,
    date_iso: Option<&str>,
    patches: &mut PatchSet,
    alloc_state: &mut CommentAllocState,
    next_rev_id: &mut u64,
) -> Result<AddCommentPatchResult, ReviewError> {
    let para = resolve_paragraph(index, selector)?;
    let end_para = if let Some(end_sel) = end_selector {
        let ep = resolve_paragraph(index, end_sel)?;
        if ep.index < para.index {
            return Err(ReviewError::Edit(format!(
                "comment end paragraph p{} precedes start paragraph p{}",
                ep.index, para.index
            )));
        }
        if ep.index > para.index {
            validate_same_comment_story(index, para, ep)?;
        }
        Some(ep)
    } else {
        None
    };
    let multi_end = end_para.filter(|ep| ep.index > para.index);

    let parent_para_id = if let Some(rep_id) = reply_to_id {
        alloc_state
            .para_id_by_comment_id
            .get(rep_id)
            .ok_or_else(|| {
                ReviewError::Edit(format!("reply target comment w:id='{rep_id}' not found"))
            })?
            .clone()
    } else {
        None
    };

    let comment_id = alloc_state.next_comment_id.max(1);
    let mut local_patches = PatchSet::new();
    let anchored_text;
    let mut rev_id_cursor = *next_rev_id;

    if let Some(needle) = target_text.filter(|s| !s.is_empty()) {
        let clusters = extract_editable_clusters_with_context(
            doc_xml,
            para.span,
            false,
            index.incoming_complex_fields(para.span.start),
        )?;
        let mut matched = None;
        for c in &clusters {
            if let Some(pos) = c.combined_text.find(needle) {
                matched = Some((c, pos, pos + needle.len()));
                break;
            }
        }
        let (cluster, m_start, m_end) = matched.ok_or_else(|| {
            ReviewError::Edit(format!(
                "comment target '{needle}' not found in p{}",
                para.index
            ))
        })?;

        let run_offsets = crate::track::cluster_run_offsets(cluster);
        let mid = &cluster.combined_text[m_start..m_end];
        let start_marker = format!(r#"<w:commentRangeStart w:id="{comment_id}"/>"#);
        let end_marker = if multi_end.is_none() {
            format!(
                r#"<w:commentRangeEnd w:id="{comment_id}"/><w:r><w:commentReference w:id="{comment_id}"/></w:r>"#
            )
        } else {
            String::new()
        };
        let (patch_span, rebuilt) = crate::track::build_wrapped_cluster_marker_patch(
            cluster,
            &run_offsets,
            m_start,
            m_end,
            &start_marker,
            &end_marker,
            rev_id_cursor,
        );
        if cluster.ins_wrapper.is_some() {
            rev_id_cursor = rev_id_cursor.saturating_add(2);
        }
        local_patches.replace(patch_span, rebuilt);
        if let Some(ep) = multi_end {
            insert_comment_end_in_para(doc_xml, ep, comment_id, &mut local_patches)?;
            let tail_paras: Vec<&str> = index.paragraphs[(para.index + 1)..=ep.index]
                .iter()
                .map(|p| p.final_text.as_str())
                .collect();
            anchored_text = format!("{mid}\n{}", tail_paras.join("\n"));
        } else {
            anchored_text = mid.to_string();
        }
    } else if let Some(ep) = multi_end {
        let p_xml = para.span.slice(doc_xml);
        if p_xml.trim_end().ends_with("</w:p>") {
            let range_start_offset = para.p_pr_end.unwrap_or_else(|| {
                para.span.start + find_open_tag_end(p_xml).map(|i| i + 1).unwrap_or(0)
            });
            local_patches.insert_at(
                range_start_offset,
                format!(r#"<w:commentRangeStart w:id="{comment_id}"/>"#),
            );
        } else if let Some(open_prefix) = p_xml.trim_end().strip_suffix("/>") {
            local_patches.replace(
                para.span,
                format!(r#"{open_prefix}><w:commentRangeStart w:id="{comment_id}"/></w:p>"#),
            );
        } else {
            return Err(ReviewError::Xml("malformed <w:p> element".into()));
        }
        insert_comment_end_in_para(doc_xml, ep, comment_id, &mut local_patches)?;
        anchored_text = index.paragraphs[para.index..=ep.index]
            .iter()
            .map(|p| p.final_text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
    } else {
        anchored_text = para.final_text.clone();
        let p_xml = para.span.slice(doc_xml);
        if let Some(rel_close) = p_xml.rfind("</w:p>") {
            let range_start_offset = para.p_pr_end.unwrap_or_else(|| {
                para.span.start + find_open_tag_end(p_xml).map(|i| i + 1).unwrap_or(0)
            });
            let range_end_offset = para.span.start + rel_close;
            if range_start_offset == range_end_offset {
                local_patches.insert_at(
                    range_start_offset,
                    format!(
                        r#"<w:commentRangeStart w:id="{comment_id}"/><w:commentRangeEnd w:id="{comment_id}"/><w:r><w:commentReference w:id="{comment_id}"/></w:r>"#
                    ),
                );
            } else {
                local_patches.insert_at(
                    range_start_offset,
                    format!(r#"<w:commentRangeStart w:id="{comment_id}"/>"#),
                );
                local_patches.insert_at(
                    range_end_offset,
                    format!(
                        r#"<w:commentRangeEnd w:id="{comment_id}"/><w:r><w:commentReference w:id="{comment_id}"/></w:r>"#
                    ),
                );
            }
        } else if let Some(open_prefix) = p_xml.trim_end().strip_suffix("/>") {
            // Self-closing empty <w:p .../> -> expand cleanly while preserving all attrs
            local_patches.replace(
                para.span,
                format!(
                    r#"{open_prefix}><w:commentRangeStart w:id="{comment_id}"/><w:commentRangeEnd w:id="{comment_id}"/><w:r><w:commentReference w:id="{comment_id}"/></w:r></w:p>"#
                ),
            );
        } else {
            return Err(ReviewError::Xml("malformed <w:p> element".into()));
        }
    }

    let para_id_hex = alloc_unique_hex_id(&mut alloc_state.used_hex, comment_id ^ 0x1A2B_3C4D);
    let durable_id_hex = alloc_unique_hex_id(&mut alloc_state.used_hex, comment_id ^ 0x5E6F_7081);

    let date = date_iso
        .map(str::to_string)
        .unwrap_or_else(crate::time_util::utc_now_iso8601);
    let init = initials
        .map(str::to_string)
        .unwrap_or_else(|| derive_initials(author));

    let comment_el = format!(
        r#"<w:comment w:id="{comment_id}" w:author="{}" w:date="{}" w:initials="{}"><w:p w14:paraId="{para_id_hex}"><w:r><w:t{}>{}</w:t></w:r></w:p></w:comment>"#,
        escape_xml_attr(author),
        escape_xml_attr(&date),
        escape_xml_attr(&init),
        space_preserve_attr(comment_text),
        escape_xml_text(comment_text)
    );

    let updated_comments_xml = if let Some(existing) = existing_comments_xml {
        let patched_root = ensure_w14_ns_on_comments(existing);
        insert_before_closing_or_expand(
            &patched_root,
            "</w:comments>",
            "<w:comments",
            &comment_el,
            "word/comments.xml",
        )?
    } else {
        let created = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14">{comment_el}</w:comments>"#
        );
        verify_well_formed_xml(&created)?;
        created
    };

    let parent_attr = parent_para_id
        .as_deref()
        .map(|pid| format!(r#" w15:paraIdParent="{}""#, escape_xml_attr(pid)))
        .unwrap_or_default();
    let ext_entry =
        format!(r#"<w15:commentEx w15:paraId="{para_id_hex}"{parent_attr} w15:done="0"/>"#);
    let updated_comments_ext_xml = if let Some(ext_xml) = existing_comments_ext_xml {
        let out = insert_before_closing_or_expand(
            ext_xml,
            "</w15:commentsEx>",
            "<w15:commentsEx",
            &ext_entry,
            "word/commentsExtended.xml",
        )?;
        Some(out)
    } else {
        let created = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w15:commentsEx xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w15">{ext_entry}</w15:commentsEx>"#
        );
        verify_well_formed_xml(&created)?;
        Some(created)
    };

    let ids_entry = format!(
        r#"<w16cid:commentId w16cid:paraId="{para_id_hex}" w16cid:durableId="{durable_id_hex}"/>"#
    );
    let updated_comments_ids_xml = if let Some(ids_xml) = existing_comments_ids_xml {
        let out = insert_before_closing_or_expand(
            ids_xml,
            "</w16cid:commentsIds>",
            "<w16cid:commentsIds",
            &ids_entry,
            "word/commentsIds.xml",
        )?;
        Some(out)
    } else {
        let created = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w16cid:commentsIds xmlns:w16cid="http://schemas.microsoft.com/office/word/2016/wordml/cid" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w16cid">{ids_entry}</w16cid:commentsIds>"#
        );
        verify_well_formed_xml(&created)?;
        Some(created)
    };

    let updated_comments_extensible_xml = match existing_comments_extensible_xml {
        Some(extensible_xml) => Some(sync_comments_extensible_on_add(
            extensible_xml,
            &durable_id_hex,
            &date,
        )?),
        None => None,
    };

    // Commit state mutations only after all validations and sidecar updates succeed.
    patches.extend(local_patches);
    *next_rev_id = rev_id_cursor;
    alloc_state.next_comment_id = comment_id + 1;
    alloc_state
        .para_id_by_comment_id
        .insert(comment_id.to_string(), Some(para_id_hex.clone()));

    Ok(AddCommentPatchResult {
        comment_id,
        para_idx: para.index,
        end_para_idx: multi_end.map(|ep| ep.index),
        para_id_hex,
        durable_id_hex,
        anchored_text,
        updated_comments_xml,
        updated_comments_ext_xml,
        updated_comments_ids_xml,
        updated_comments_extensible_xml,
    })
}

/// Inserts a reviewer comment (or reply) across OOXML comment parts and synchronizes
/// `word/commentsExtensible.xml` (`w16cex:commentExtensible` + `w16cex:dateUtc`) when present.
#[allow(clippy::too_many_arguments)]
pub fn add_comment_with_range_and_extensible(
    doc_xml: &str,
    existing_comments_xml: Option<&str>,
    existing_comments_ext_xml: Option<&str>,
    existing_comments_ids_xml: Option<&str>,
    existing_comments_extensible_xml: Option<&str>,
    selector: &ParaSelector,
    end_selector: Option<&ParaSelector>,
    target_text: Option<&str>,
    comment_text: &str,
    author: &str,
    initials: Option<&str>,
    reply_to_id: Option<&str>,
    date_iso: Option<&str>,
) -> Result<(AddCommentResult, Option<String>), ReviewError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let mut alloc_state = CommentAllocState::from_parts(
        &index,
        existing_comments_xml,
        existing_comments_ext_xml,
        existing_comments_ids_xml,
        existing_comments_extensible_xml,
    )?;
    let mut patches = PatchSet::new();
    let mut next_rev_id = index.revision_stats.max_id.saturating_add(1);
    let patch_res = add_comment_into_patches(
        doc_xml,
        &index,
        existing_comments_xml,
        existing_comments_ext_xml,
        existing_comments_ids_xml,
        existing_comments_extensible_xml,
        selector,
        end_selector,
        target_text,
        comment_text,
        author,
        initials,
        reply_to_id,
        date_iso,
        &mut patches,
        &mut alloc_state,
        &mut next_rev_id,
    )?;

    let updated_doc_xml = patches.apply(doc_xml)?;
    verify_well_formed_xml(&updated_doc_xml)?;

    Ok((
        AddCommentResult {
            comment_id: patch_res.comment_id,
            para_idx: patch_res.para_idx,
            para_id_hex: patch_res.para_id_hex,
            durable_id_hex: patch_res.durable_id_hex,
            anchored_text: patch_res.anchored_text,
            updated_doc_xml,
            updated_comments_xml: patch_res.updated_comments_xml,
            updated_comments_ext_xml: patch_res.updated_comments_ext_xml,
            updated_comments_ids_xml: patch_res.updated_comments_ids_xml,
        },
        patch_res.updated_comments_extensible_xml,
    ))
}

/// Appends a `<w16cex:commentExtensible>` entry with `w16cex:durableId` and `w16cex:dateUtc`
/// to an existing `word/commentsExtensible.xml` payload.
pub fn sync_comments_extensible_on_add(
    extensible_xml: &str,
    durable_id_hex: &str,
    date_utc: &str,
) -> Result<String, ReviewError> {
    let entry = format!(
        r#"<w16cex:commentExtensible w16cex:durableId="{}" w16cex:dateUtc="{}"/>"#,
        escape_xml_attr(durable_id_hex),
        escape_xml_attr(date_utc)
    );
    let patched_root = ensure_w16cex_ns_on_extensible(extensible_xml);
    if patched_root.contains("</w16cex:commentsExtensible>")
        || patched_root.contains("<w16cex:commentsExtensible")
    {
        insert_before_closing_or_expand(
            &patched_root,
            "</w16cex:commentsExtensible>",
            "<w16cex:commentsExtensible",
            &entry,
            "word/commentsExtensible.xml",
        )
    } else {
        insert_before_closing_or_expand(
            &patched_root,
            "</commentsExtensible>",
            "<commentsExtensible",
            &entry,
            "word/commentsExtensible.xml",
        )
    }
}

fn ensure_w16cex_ns_on_extensible(extensible_xml: &str) -> String {
    if extensible_xml.contains("xmlns:w16cex=") {
        return extensible_xml.to_string();
    }
    let root_pos = extensible_xml
        .find("<w16cex:commentsExtensible")
        .or_else(|| extensible_xml.find("<commentsExtensible"));
    if let Some(pos) = root_pos {
        let rest = &extensible_xml[pos..];
        if let Some(gt) = find_open_tag_end(rest) {
            let mut ins = pos + gt;
            if ins > pos && extensible_xml.as_bytes()[ins - 1] == b'/' {
                ins -= 1;
            }
            let mut out = String::with_capacity(extensible_xml.len() + 80);
            out.push_str(&extensible_xml[..ins]);
            out.push_str(
                r#" xmlns:w16cex="http://schemas.microsoft.com/office/word/2018/wordml/cex""#,
            );
            out.push_str(&extensible_xml[ins..]);
            return out;
        }
    }
    extensible_xml.to_string()
}

/// Toggles `w15:done="1"` / `"0"` on the `w15:commentEx` entry in `word/commentsExtended.xml`
/// matching the comment's `w14:paraId` in `word/comments.xml`, cascading across all descendant
/// replies linked via `w15:paraIdParent`.
pub fn resolve_comment(
    comments_xml: &str,
    comments_ext_xml: &str,
    comment_id: &str,
    done: bool,
) -> Result<(String, bool), ReviewError> {
    let comments = parse_comments(comments_xml)?;
    let target = comments
        .iter()
        .find(|c| c.id == comment_id)
        .ok_or_else(|| ReviewError::Edit(format!("comment w:id='{comment_id}' not found")))?;
    let para_id = target.para_id.as_deref().ok_or_else(|| {
        ReviewError::Edit(format!(
            "comment w:id='{comment_id}' has no w14:paraId in word/comments.xml"
        ))
    })?;

    let ext_map = parse_comments_ext_map(comments_ext_xml)?;
    let mut children_by_parent_para: HashMap<String, Vec<String>> = HashMap::new();
    for (child_pid, (_, parent_pid_opt)) in &ext_map {
        if let Some(parent_pid) = parent_pid_opt {
            children_by_parent_para
                .entry(parent_pid.clone())
                .or_default()
                .push(child_pid.clone());
        }
    }

    let root_pid = para_id.to_ascii_uppercase();
    let mut target_para_ids: HashSet<String> = HashSet::new();
    let mut queue: Vec<String> = vec![root_pid.clone()];
    while let Some(cur_pid) = queue.pop() {
        if !target_para_ids.insert(cur_pid.clone()) {
            continue;
        }
        if let Some(child_pids) = children_by_parent_para.get(&cur_pid) {
            for child_pid in child_pids {
                queue.push(child_pid.clone());
            }
        }
    }

    let desired_done = if done { "1" } else { "0" };
    let mut reader = Reader::from_str(comments_ext_xml);
    reader.config_mut().trim_text(false);

    let mut patches = PatchSet::new();
    let mut found_root = false;
    let mut any_changed = false;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Empty(ref e) | Event::Start(ref e) if e.local_name().as_ref() == "commentEx" => {
                let is_self_closing = matches!(ev, Event::Empty(_));
                let qname = e.name().as_ref().to_string();
                let mut entry_attrs = Vec::new();
                let mut entry_para_id: Option<String> = None;
                for attr in e.attributes().flatten() {
                    let k = attr.key.as_ref().to_string();
                    let v = attr
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| attr.value.to_string());
                    if attr.key.local_name().as_ref() == "paraId" {
                        entry_para_id = Some(v.to_ascii_uppercase());
                    }
                    entry_attrs.push((k, v));
                }

                if let Some(ref pid) = entry_para_id
                    && target_para_ids.contains(pid)
                {
                    if pid == &root_pid {
                        found_root = true;
                    }
                    let existing_done = entry_attrs
                        .iter()
                        .find(|(k, _)| k == "w15:done" || k.ends_with(":done") || k == "done")
                        .map(|(_, v)| v.as_str());
                    if existing_done != Some(desired_done) {
                        let mut replaced_done = false;
                        let mut rebuilt = format!("<{qname}");
                        for (k, v) in &entry_attrs {
                            let val = if k == "w15:done" || k.ends_with(":done") || k == "done" {
                                replaced_done = true;
                                desired_done
                            } else {
                                v.as_str()
                            };
                            rebuilt.push_str(&format!(r#" {k}="{}""#, escape_xml_attr(val)));
                        }
                        if !replaced_done {
                            rebuilt.push_str(&format!(r#" w15:done="{desired_done}""#));
                        }
                        if is_self_closing {
                            rebuilt.push_str("/>");
                        } else {
                            rebuilt.push('>');
                        }
                        patches.replace(
                            ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                            rebuilt,
                        );
                        any_changed = true;
                    }
                }
            }
            _ => {}
        }
    }

    if !found_root {
        return Err(ReviewError::Edit(format!(
            "commentEx entry for paraId '{para_id}' (comment w:id='{comment_id}') not found in word/commentsExtended.xml"
        )));
    }

    if !any_changed {
        return Ok((comments_ext_xml.to_string(), false));
    }

    let updated = patches.apply(comments_ext_xml)?;
    Ok((updated, true))
}

fn insert_comment_end_in_para(
    doc_xml: &str,
    ep: &wordx_span::ParagraphSpan,
    comment_id: u64,
    patches: &mut PatchSet,
) -> Result<(), ReviewError> {
    let ep_xml = ep.span.slice(doc_xml);
    if let Some(rel_close) = ep_xml.rfind("</w:p>") {
        patches.insert_at(
            ep.span.start + rel_close,
            format!(
                r#"<w:commentRangeEnd w:id="{comment_id}"/><w:r><w:commentReference w:id="{comment_id}"/></w:r>"#
            ),
        );
        Ok(())
    } else if let Some(open_prefix) = ep_xml.trim_end().strip_suffix("/>") {
        patches.replace(
            ep.span,
            format!(
                r#"{open_prefix}><w:commentRangeEnd w:id="{comment_id}"/><w:r><w:commentReference w:id="{comment_id}"/></w:r></w:p>"#
            ),
        );
        Ok(())
    } else {
        Err(ReviewError::Xml("malformed <w:p> element".into()))
    }
}

/// Selectively deletes comment `comment_id` (and optionally descendant replies) across all
/// OOXML comment parts, also removing matching `<w16cex:commentExtensible>` entries from
/// `word/commentsExtensible.xml` when present.
pub fn delete_comment_with_extensible(
    doc_xml: &str,
    comments_xml: &str,
    comments_ext_xml: Option<&str>,
    comments_ids_xml: Option<&str>,
    comments_extensible_xml: Option<&str>,
    comment_id: &str,
    cascade: bool,
) -> Result<(DeleteCommentResult, Option<String>), ReviewError> {
    let comments = parse_comments(comments_xml)?;
    let target = comments
        .iter()
        .find(|c| c.id == comment_id)
        .ok_or_else(|| ReviewError::Edit(format!("comment w:id='{comment_id}' not found")))?;

    let ext_map = match comments_ext_xml {
        Some(ext) => parse_comments_ext_map(ext)?,
        None => HashMap::new(),
    };

    let mut para_to_id: HashMap<String, String> = HashMap::new();
    let mut id_to_para: HashMap<String, String> = HashMap::new();
    for c in &comments {
        if let Some(ref pid) = c.para_id {
            let up = pid.to_ascii_uppercase();
            para_to_id.insert(up.clone(), c.id.clone());
            id_to_para.insert(c.id.clone(), up);
        }
    }

    let mut children_by_parent_para: HashMap<String, Vec<String>> = HashMap::new();
    for (child_pid, (_, parent_pid_opt)) in &ext_map {
        if let Some(parent_pid) = parent_pid_opt {
            children_by_parent_para
                .entry(parent_pid.clone())
                .or_default()
                .push(child_pid.clone());
        }
    }

    let mut deleted_ids: Vec<String> = Vec::new();
    let mut deleted_id_set: HashSet<String> = HashSet::new();
    let mut deleted_para_set: HashSet<String> = HashSet::new();
    let mut reparent_targets: HashMap<String, Option<String>> = HashMap::new();
    let mut reparented_ids: Vec<String> = Vec::new();

    if cascade {
        let mut queue: Vec<String> = vec![comment_id.to_string()];
        while let Some(cur_id) = queue.pop() {
            if !deleted_id_set.insert(cur_id.clone()) {
                continue;
            }
            deleted_ids.push(cur_id.clone());
            if let Some(cur_pid) = id_to_para.get(&cur_id).cloned() {
                deleted_para_set.insert(cur_pid.clone());
                if let Some(child_pids) = children_by_parent_para.get(&cur_pid) {
                    for child_pid in child_pids {
                        if let Some(child_id) = para_to_id.get(child_pid) {
                            queue.push(child_id.clone());
                        } else {
                            deleted_para_set.insert(child_pid.clone());
                        }
                    }
                }
            }
        }
    } else {
        deleted_ids.push(comment_id.to_string());
        deleted_id_set.insert(comment_id.to_string());
        if let Some(ref pid) = target.para_id {
            let target_pid = pid.to_ascii_uppercase();
            deleted_para_set.insert(target_pid.clone());
            let grandparent_pid = ext_map
                .get(&target_pid)
                .and_then(|(_, parent)| parent.clone());
            if let Some(child_pids) = children_by_parent_para.get(&target_pid) {
                for child_pid in child_pids {
                    reparent_targets.insert(child_pid.clone(), grandparent_pid.clone());
                    if let Some(cid) = para_to_id.get(child_pid) {
                        reparented_ids.push(cid.clone());
                    }
                }
            }
        }
    }

    let (updated_doc_xml, removed_doc_markers) =
        delete_comment_markers_in_doc_xml(doc_xml, &deleted_id_set)?;
    let updated_comments_xml = delete_comments_in_comments_xml(comments_xml, &deleted_id_set)?;
    let updated_comments_ext_xml = match comments_ext_xml {
        Some(ext) => Some(update_comments_ext_on_delete(
            ext,
            &deleted_para_set,
            &reparent_targets,
        )?),
        None => None,
    };
    let deleted_durable_ids = match (comments_extensible_xml, comments_ids_xml) {
        (Some(_), Some(ids)) => collect_durable_ids_for_para_ids(ids, &deleted_para_set)?,
        _ => HashSet::new(),
    };
    let updated_comments_ids_xml = match comments_ids_xml {
        Some(ids) => Some(delete_entries_in_comments_ids_xml(ids, &deleted_para_set)?),
        None => None,
    };
    let updated_comments_extensible_xml = match comments_extensible_xml {
        Some(extensible) => Some(delete_entries_in_comments_extensible_xml(
            extensible,
            &deleted_durable_ids,
        )?),
        None => None,
    };

    Ok((
        DeleteCommentResult {
            deleted_ids,
            reparented_ids,
            removed_doc_markers,
            updated_doc_xml,
            updated_comments_xml,
            updated_comments_ext_xml,
            updated_comments_ids_xml,
        },
        updated_comments_extensible_xml,
    ))
}

pub(crate) fn strip_comment_markers_in_doc_xml(
    doc_xml: &str,
    filter_ids: Option<&HashSet<String>>,
) -> Result<(String, usize), ReviewError> {
    struct CommentRunState {
        depth: usize,
        start: usize,
        has_other_content: bool,
        has_kept_comment_ref: bool,
        has_matched_ref: bool,
        matched_marker_spans: Vec<ByteSpan>,
    }

    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut removed = 0usize;

    let mut depth = 0usize;
    let mut run_stack: Vec<CommentRunState> = Vec::new();
    let mut pending_marker: Option<(usize, usize, bool, bool)> = None;

    let id_matches = |e: &quick_xml::events::BytesStart<'_>| -> bool {
        match filter_ids {
            None => true,
            Some(ids) => {
                wordx_span::attr_value_lossy(e, "w:id").is_some_and(|id| ids.contains(&id))
            }
        }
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
                let tag = qn.as_ref();
                if tag == "w:r" {
                    if let Some(outer) = run_stack.last_mut()
                        && depth == outer.depth + 1
                    {
                        outer.has_other_content = true;
                    }
                    run_stack.push(CommentRunState {
                        depth,
                        start: ev_start,
                        has_other_content: false,
                        has_kept_comment_ref: false,
                        has_matched_ref: false,
                        matched_marker_spans: Vec::new(),
                    });
                } else if matches!(tag, "w:commentRangeStart" | "w:commentRangeEnd") {
                    let matched = id_matches(e);
                    pending_marker = Some((ev_start, depth, false, matched));
                    if !matched
                        && let Some(top) = run_stack.last_mut()
                        && depth == top.depth + 1
                    {
                        top.has_other_content = true;
                    }
                } else if tag == "w:commentReference" {
                    let matched = id_matches(e);
                    pending_marker = Some((ev_start, depth, true, matched));
                } else if let Some(top) = run_stack.last_mut()
                    && depth == top.depth + 1
                    && tag != "w:rPr"
                {
                    top.has_other_content = true;
                }
            }
            Event::Empty(ref e) => {
                let child_depth = depth + 1;
                let qn = e.name();
                let tag = qn.as_ref();
                match tag {
                    "w:commentRangeStart" | "w:commentRangeEnd" => {
                        let matched = id_matches(e);
                        let sp = ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        };
                        if let Some(top) = run_stack.last_mut()
                            && child_depth == top.depth + 1
                        {
                            if matched {
                                top.matched_marker_spans.push(sp);
                                removed += 1;
                            } else {
                                top.has_other_content = true;
                            }
                        } else if matched {
                            patches.delete(sp);
                            removed += 1;
                        }
                    }
                    "w:commentReference" => {
                        let matched = id_matches(e);
                        let sp = ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        };
                        if let Some(top) = run_stack.last_mut()
                            && child_depth == top.depth + 1
                        {
                            if matched {
                                top.has_matched_ref = true;
                                top.matched_marker_spans.push(sp);
                                removed += 1;
                            } else {
                                top.has_kept_comment_ref = true;
                            }
                        } else if matched {
                            patches.delete(sp);
                            removed += 1;
                        }
                    }
                    _ => {
                        if let Some(top) = run_stack.last_mut()
                            && child_depth == top.depth + 1
                            && tag != "w:rPr"
                        {
                            top.has_other_content = true;
                        }
                    }
                }
            }
            Event::End(ref e) => {
                let closing_depth = depth;
                depth = depth.saturating_sub(1);
                let qn = e.name();
                let tag = qn.as_ref();

                if let Some((start, m_depth, is_ref, matched)) = pending_marker
                    && closing_depth == m_depth
                    && matches!(
                        tag,
                        "w:commentRangeStart" | "w:commentRangeEnd" | "w:commentReference"
                    )
                {
                    pending_marker = None;
                    let sp = ByteSpan { start, end: ev_end };
                    if is_ref {
                        if let Some(top) = run_stack.last_mut()
                            && closing_depth == top.depth + 1
                        {
                            if matched {
                                top.has_matched_ref = true;
                                top.matched_marker_spans.push(sp);
                                removed += 1;
                            } else {
                                top.has_kept_comment_ref = true;
                            }
                        } else if matched {
                            patches.delete(sp);
                            removed += 1;
                        }
                    } else if let Some(top) = run_stack.last_mut()
                        && closing_depth == top.depth + 1
                    {
                        if matched {
                            top.matched_marker_spans.push(sp);
                            removed += 1;
                        }
                    } else if matched {
                        patches.delete(sp);
                        removed += 1;
                    }
                    continue;
                }

                if tag == "w:r"
                    && run_stack
                        .last()
                        .is_some_and(|top| top.depth == closing_depth)
                    && let Some(done) = run_stack.pop()
                    && !done.matched_marker_spans.is_empty()
                {
                    if done.has_matched_ref && !done.has_other_content && !done.has_kept_comment_ref
                    {
                        patches.delete(ByteSpan {
                            start: done.start,
                            end: ev_end,
                        });
                    } else {
                        for sp in done.matched_marker_spans {
                            patches.delete(sp);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let updated = patches.apply(doc_xml)?;
    Ok((updated, removed))
}

fn delete_comment_markers_in_doc_xml(
    doc_xml: &str,
    deleted_ids: &HashSet<String>,
) -> Result<(String, usize), ReviewError> {
    strip_comment_markers_in_doc_xml(doc_xml, Some(deleted_ids))
}

fn delete_comments_in_comments_xml(
    comments_xml: &str,
    deleted_ids: &HashSet<String>,
) -> Result<String, ReviewError> {
    let mut reader = Reader::from_str(comments_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut deleting_start: Option<usize> = None;
    let mut nested_depth = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if e.name().as_ref() == "w:comment" {
                    if deleting_start.is_some() {
                        nested_depth += 1;
                    } else if wordx_span::attr_value_lossy(e, "w:id")
                        .is_some_and(|id| deleted_ids.contains(&id))
                    {
                        deleting_start = Some(ev_start);
                        nested_depth = 0;
                    }
                } else if deleting_start.is_some() {
                    nested_depth += 1;
                }
            }
            Event::Empty(ref e) => {
                if e.name().as_ref() == "w:comment"
                    && deleting_start.is_none()
                    && wordx_span::attr_value_lossy(e, "w:id")
                        .is_some_and(|id| deleted_ids.contains(&id))
                {
                    patches.delete(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                }
            }
            Event::End(_) => {
                if let Some(start) = deleting_start {
                    if nested_depth == 0 {
                        patches.delete(ByteSpan { start, end: ev_end });
                        deleting_start = None;
                    } else {
                        nested_depth -= 1;
                    }
                }
            }
            _ => {}
        }
    }

    Ok(patches.apply(comments_xml)?)
}

fn update_comments_ext_on_delete(
    ext_xml: &str,
    deleted_para_ids: &HashSet<String>,
    reparent_targets: &HashMap<String, Option<String>>,
) -> Result<String, ReviewError> {
    let mut reader = Reader::from_str(ext_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut deleting_start: Option<usize> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Empty(ref e) | Event::Start(ref e) if e.local_name().as_ref() == "commentEx" => {
                let is_empty = matches!(ev, Event::Empty(_));
                let mut para_id: Option<String> = None;
                let mut attrs: Vec<(String, String)> = Vec::new();
                for attr in e.attributes().flatten() {
                    let k = attr.key.as_ref().to_string();
                    let v = attr
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| attr.value.to_string());
                    if attr.key.local_name().as_ref() == "paraId" {
                        para_id = Some(v.to_ascii_uppercase());
                    }
                    attrs.push((k, v));
                }

                if let Some(ref pid) = para_id {
                    if deleted_para_ids.contains(pid) {
                        if is_empty {
                            patches.delete(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                        } else {
                            deleting_start = Some(ev_start);
                        }
                    } else if let Some(new_parent) = reparent_targets.get(pid) {
                        let qname = e.name().as_ref().to_string();
                        let mut rebuilt = format!("<{qname}");
                        let mut wrote_parent = false;
                        for (k, v) in &attrs {
                            let local = k.rsplit(':').next().unwrap_or(k.as_str());
                            if local == "paraIdParent" {
                                if let Some(gp) = new_parent {
                                    rebuilt.push_str(&format!(r#" {k}="{}""#, escape_xml_attr(gp)));
                                    wrote_parent = true;
                                }
                            } else {
                                rebuilt.push_str(&format!(r#" {k}="{}""#, escape_xml_attr(v)));
                            }
                        }
                        if !wrote_parent && let Some(gp) = new_parent {
                            rebuilt.push_str(&format!(
                                r#" w15:paraIdParent="{}""#,
                                escape_xml_attr(gp)
                            ));
                        }
                        if is_empty {
                            rebuilt.push_str("/>");
                        } else {
                            rebuilt.push('>');
                        }
                        patches.replace(
                            ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                            rebuilt,
                        );
                    }
                }
            }
            Event::End(ref e) if e.local_name().as_ref() == "commentEx" => {
                if let Some(start) = deleting_start.take() {
                    patches.delete(ByteSpan { start, end: ev_end });
                }
            }
            _ => {}
        }
    }

    Ok(patches.apply(ext_xml)?)
}

fn collect_durable_ids_for_para_ids(
    ids_xml: &str,
    para_ids: &HashSet<String>,
) -> Result<HashSet<String>, ReviewError> {
    let mut reader = Reader::from_str(ids_xml);
    reader.config_mut().trim_text(false);
    let mut durable_ids = HashSet::new();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Empty(ref e)) | Ok(Event::Start(ref e))
                if e.local_name().as_ref() == "commentId" =>
            {
                let mut para_id: Option<String> = None;
                let mut durable_id: Option<String> = None;
                for attr in e.attributes().flatten() {
                    match attr.key.local_name().as_ref() {
                        "paraId" => {
                            para_id = Some(
                                wordx_span::decode_attr_lossy(&attr)
                                    .trim()
                                    .to_ascii_uppercase(),
                            )
                        }
                        "durableId" => {
                            durable_id = Some(
                                wordx_span::decode_attr_lossy(&attr)
                                    .trim()
                                    .to_ascii_uppercase(),
                            )
                        }
                        _ => {}
                    }
                }
                if para_id.is_some_and(|p| para_ids.contains(&p))
                    && let Some(did) = durable_id
                {
                    durable_ids.insert(did);
                }
            }
            Ok(_) => {}
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
        }
    }

    Ok(durable_ids)
}

fn delete_elements_by_attr(
    xml: &str,
    element_local: &str,
    attr_local: &str,
    deleted_values: &HashSet<String>,
) -> Result<String, ReviewError> {
    if deleted_values.is_empty() {
        return Ok(xml.to_string());
    }
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut deleting_start: Option<usize> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Empty(ref e) | Event::Start(ref e)
                if deleting_start.is_none() && e.local_name().as_ref() == element_local =>
            {
                let is_empty = matches!(ev, Event::Empty(_));
                let mut attr_val: Option<String> = None;
                for attr in e.attributes().flatten() {
                    if attr.key.local_name().as_ref() == attr_local {
                        attr_val = Some(
                            wordx_span::decode_attr_lossy(&attr)
                                .trim()
                                .to_ascii_uppercase(),
                        );
                    }
                }
                if attr_val.is_some_and(|v| deleted_values.contains(&v)) {
                    if is_empty {
                        patches.delete(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    } else {
                        deleting_start = Some(ev_start);
                    }
                }
            }
            Event::End(ref e) if e.local_name().as_ref() == element_local => {
                if let Some(start) = deleting_start.take() {
                    patches.delete(ByteSpan { start, end: ev_end });
                }
            }
            _ => {}
        }
    }

    Ok(patches.apply(xml)?)
}

fn delete_entries_in_comments_ids_xml(
    ids_xml: &str,
    deleted_para_ids: &HashSet<String>,
) -> Result<String, ReviewError> {
    delete_elements_by_attr(ids_xml, "commentId", "paraId", deleted_para_ids)
}

fn delete_entries_in_comments_extensible_xml(
    extensible_xml: &str,
    deleted_durable_ids: &HashSet<String>,
) -> Result<String, ReviewError> {
    delete_elements_by_attr(
        extensible_xml,
        "commentExtensible",
        "durableId",
        deleted_durable_ids,
    )
}

/// Ensures `[Content_Types].xml` idempotently declares `/word/comments.xml`,
/// `/word/commentsExtended.xml`, and `/word/commentsIds.xml`.
pub fn ensure_comments_in_content_types(ct_xml: &str) -> Result<(String, bool), ReviewError> {
    let mut reader = Reader::from_str(ct_xml);
    reader.config_mut().trim_text(false);
    let mut existing_parts: HashSet<String> = HashSet::new();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == "Override" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "PartName" {
                            existing_parts.insert(wordx_span::decode_attr_lossy(&attr));
                        }
                    }
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    let required = [
        ("/word/comments.xml", COMMENTS_CONTENT_TYPE),
        ("/word/commentsExtended.xml", COMMENTS_EXT_CONTENT_TYPE),
        ("/word/commentsIds.xml", COMMENTS_IDS_CONTENT_TYPE),
    ];

    let mut additions = String::new();
    for (part, ctype) in required {
        if !existing_parts.contains(part) {
            additions.push_str(&format!(
                r#"<Override PartName="{part}" ContentType="{ctype}"/>"#
            ));
        }
    }

    if additions.is_empty() {
        return Ok((ct_xml.to_string(), false));
    }

    let out = insert_before_closing_or_expand(
        ct_xml,
        "</Types>",
        "<Types",
        &additions,
        "[Content_Types].xml",
    )?;
    Ok((out, true))
}

/// Ensures `word/_rels/document.xml.rels` idempotently links `comments.xml`,
/// `commentsExtended.xml`, and `commentsIds.xml`.
pub fn ensure_comments_in_rels(rels_xml: &str) -> Result<(String, bool), ReviewError> {
    let mut reader = Reader::from_str(rels_xml);
    reader.config_mut().trim_text(false);
    let mut max_id = 0usize;
    let mut existing_targets: HashSet<String> = HashSet::new();
    let mut existing_types: HashSet<String> = HashSet::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == "Relationship" {
                    for attr in e.attributes().flatten() {
                        let val = wordx_span::decode_attr_lossy(&attr);
                        match attr.key.as_ref() {
                            "Id" => {
                                if let Some(num) =
                                    val.strip_prefix("rId").and_then(|s| s.parse().ok())
                                {
                                    max_id = max_id.max(num);
                                }
                            }
                            "Target" => {
                                existing_targets.insert(val);
                            }
                            "Type" => {
                                existing_types.insert(val);
                            }
                            _ => {}
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    let required = [
        ("comments.xml", COMMENTS_REL_TYPE),
        ("commentsExtended.xml", COMMENTS_EXT_REL_TYPE),
        ("commentsIds.xml", COMMENTS_IDS_REL_TYPE),
    ];

    let mut additions = String::new();
    let mut next_id = max_id + 1;
    for (target, rel_type) in required {
        let already = existing_types.contains(rel_type)
            || existing_targets.iter().any(|t| {
                t == target || t == &format!("/word/{target}") || t.ends_with(&format!("/{target}"))
            });
        if !already {
            additions.push_str(&format!(
                r#"<Relationship Id="rId{next_id}" Type="{rel_type}" Target="{target}"/>"#
            ));
            next_id += 1;
        }
    }

    if additions.is_empty() {
        return Ok((rels_xml.to_string(), false));
    }

    let out = insert_before_closing_or_expand(
        rels_xml,
        "</Relationships>",
        "<Relationships",
        &additions,
        "word/_rels/document.xml.rels",
    )?;
    Ok((out, true))
}

pub(crate) fn insert_before_closing_or_expand(
    xml: &str,
    close_tag: &str,
    open_prefix: &str,
    fragment: &str,
    part_label: &str,
) -> Result<String, ReviewError> {
    let mut patches = PatchSet::new();
    if let Some(close) = xml.rfind(close_tag) {
        patches.insert_at(close, fragment);
        return Ok(patches.apply(xml)?);
    }
    if let Some(open_pos) = xml.find(open_prefix)
        && let Some(rel_end) = xml[open_pos..].find("/>")
    {
        let slash_pos = open_pos + rel_end;
        let tag_name = close_tag.trim_start_matches("</").trim_end_matches('>');
        patches.replace(
            ByteSpan {
                start: slash_pos,
                end: slash_pos + 2,
            },
            format!(">{fragment}</{tag_name}>"),
        );
        return Ok(patches.apply(xml)?);
    }
    Err(ReviewError::Xml(format!(
        "missing {close_tag} in {part_label}"
    )))
}

pub(crate) fn find_open_tag_end(xml: &str) -> Option<usize> {
    let bytes = xml.as_bytes();
    let mut quote: Option<u8> = None;
    for (idx, &b) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(idx);
        }
    }
    None
}

pub(crate) fn sync_root_xmlns_and_ignorable(
    target_xml: &str,
    source_xml: &str,
) -> Result<String, ReviewError> {
    let find_root = |xml: &str| -> Option<(usize, usize)> {
        let mut reader = Reader::from_str(xml);
        reader.config_mut().trim_text(false);
        loop {
            let start = reader.buffer_position() as usize;
            match reader.read_event() {
                Ok(Event::Start(_)) | Ok(Event::Empty(_)) => {
                    let end = reader.buffer_position() as usize;
                    return Some((start, end));
                }
                Ok(Event::Eof) | Err(_) => return None,
                _ => {}
            }
        }
    };

    let Some((t_start, t_end)) = find_root(target_xml) else {
        return Ok(target_xml.to_string());
    };
    let Some((s_start, s_end)) = find_root(source_xml) else {
        return Ok(target_xml.to_string());
    };
    let target_tag = &target_xml[t_start..t_end];
    let source_tag = &source_xml[s_start..s_end];

    let parse_root_ns = |tag: &str| -> (Vec<(String, String)>, Vec<String>, bool) {
        let mut reader = Reader::from_str(tag);
        let mut xmlns = Vec::new();
        let mut ignorable = Vec::new();
        let mut has_ignorable = false;
        if let Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) = reader.read_event() {
            for attr in e.attributes().flatten() {
                let k = attr.key.as_ref();
                let v = wordx_span::decode_attr_lossy(&attr);
                if k == "xmlns" || k.starts_with("xmlns:") {
                    xmlns.push((k.to_string(), v));
                } else if k == "mc:Ignorable" {
                    has_ignorable = true;
                    for p in v.split_whitespace() {
                        if !ignorable.iter().any(|x| x == p) {
                            ignorable.push(p.to_string());
                        }
                    }
                }
            }
        }
        (xmlns, ignorable, has_ignorable)
    };

    let (target_xmlns, target_ign, has_ign_attr) = parse_root_ns(target_tag);
    let (source_xmlns, source_ign, _) = parse_root_ns(source_tag);

    let mut target_ns_keys: HashSet<String> = target_xmlns.iter().map(|(k, _)| k.clone()).collect();
    let mut declared_prefixes: HashSet<String> = target_xmlns
        .iter()
        .filter_map(|(k, v)| {
            (!v.trim().is_empty())
                .then(|| k.strip_prefix("xmlns:").map(str::to_string))
                .flatten()
        })
        .collect();

    let mut missing = String::new();
    for (k, v) in source_xmlns {
        if target_ns_keys.insert(k.clone()) {
            if let Some(pref) = k.strip_prefix("xmlns:")
                && !v.trim().is_empty()
            {
                declared_prefixes.insert(pref.to_string());
            }
            missing.push(' ');
            missing.push_str(&k);
            missing.push_str(r#"=""#);
            missing.push_str(&escape_xml_attr(&v));
            missing.push('"');
        }
    }

    let mut merged_ign = target_ign.clone();
    for pref in source_ign {
        if declared_prefixes.contains(&pref) && !merged_ign.iter().any(|x| x == &pref) {
            merged_ign.push(pref);
        }
    }
    let ign_changed = merged_ign != target_ign;
    if missing.is_empty() && !ign_changed {
        return Ok(target_xml.to_string());
    }

    let ign_val = merged_ign.join(" ");
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    if ign_changed {
        if has_ign_attr {
            for attr in crate::sanitize::scan_tag_attributes(target_tag) {
                if attr.name == "mc:Ignorable" {
                    edits.push((
                        t_start + attr.val_start,
                        t_start + attr.val_end,
                        escape_xml_attr(&ign_val),
                    ));
                    break;
                }
            }
        } else if !ign_val.is_empty() && declared_prefixes.contains("mc") {
            missing.push_str(&format!(r#" mc:Ignorable="{}""#, escape_xml_attr(&ign_val)));
        }
    }

    if !missing.is_empty() {
        let insert_at = if target_tag.ends_with("/>") {
            t_end - 2
        } else {
            t_end - 1
        };
        edits.push((insert_at, insert_at, missing));
    }

    if edits.is_empty() {
        return Ok(target_xml.to_string());
    }
    edits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut out = target_xml.to_string();
    for (s, e, repl) in edits {
        out.replace_range(s..e, &repl);
    }
    verify_well_formed_xml(&out)?;
    Ok(out)
}

pub(crate) fn collect_hex_ids(xml: &str, used_hex: &mut HashSet<String>) {
    let mut reader = Reader::from_str(xml);
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                for attr in e.attributes().flatten() {
                    let lname = attr.key.local_name();
                    if matches!(lname.as_ref(), "paraId" | "paraIdParent" | "durableId") {
                        used_hex.insert(
                            wordx_span::decode_attr_lossy(&attr)
                                .trim()
                                .to_ascii_uppercase(),
                        );
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
}

pub(crate) fn ensure_w14_ns_on_comments(comments_xml: &str) -> String {
    if comments_xml.contains("xmlns:w14=") {
        return comments_xml.to_string();
    }
    if let Some(pos) = comments_xml.find("<w:comments") {
        let rest = &comments_xml[pos..];
        if let Some(gt) = find_open_tag_end(rest) {
            let mut ins = pos + gt;
            if ins > pos && comments_xml.as_bytes()[ins - 1] == b'/' {
                ins -= 1;
            }
            let mut out = String::with_capacity(comments_xml.len() + 64);
            out.push_str(&comments_xml[..ins]);
            out.push_str(r#" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml""#);
            out.push_str(&comments_xml[ins..]);
            return out;
        }
    }
    comments_xml.to_string()
}

pub(crate) fn alloc_unique_hex_id(used: &mut HashSet<String>, seed_hint: u64) -> String {
    let mut seed = (seed_hint.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1) & 0x7FFF_FFFF;
    loop {
        let cand = format!("{seed:08X}");
        if used.insert(cand.clone()) {
            return cand;
        }
        seed = (seed.wrapping_add(17)) & 0x7FFF_FFFF;
    }
}

pub(crate) fn derive_initials(author: &str) -> String {
    let chars: String = author
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(3)
        .collect();
    if chars.is_empty() {
        "W".to_string()
    } else {
        chars
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_comment_with_target_anchor_and_extended_ids_and_reads_anchor() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>The tropical circulation weakens steadily.</w:t></w:r></w:p></w:body></w:document>"#;
        let ext = r#"<?xml version="1.0" encoding="UTF-8"?><w15:commentsEx xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml"></w15:commentsEx>"#;
        let ids = r#"<?xml version="1.0" encoding="UTF-8"?><w16cid:commentsIds xmlns:w16cid="http://schemas.microsoft.com/office/word/2016/wordml/cid"></w16cid:commentsIds>"#;

        let (res, _) = add_comment_with_range_and_extensible(
            doc,
            None,
            Some(ext),
            Some(ids),
            None,
            &ParaSelector::Index(0),
            None,
            Some("tropical circulation"),
            "Define latitude bounds clearly.",
            "Reviewer 2",
            None,
            None,
            Some("2026-11-30T00:00:00Z"),
        )
        .unwrap();

        assert_eq!(res.comment_id, 1);
        assert_eq!(res.anchored_text, "tropical circulation");
        verify_well_formed_xml(&res.updated_doc_xml).unwrap();
        verify_well_formed_xml(&res.updated_comments_xml).unwrap();
        assert!(
            res.updated_comments_ext_xml
                .as_deref()
                .unwrap()
                .contains(&res.para_id_hex)
        );
        assert!(
            res.updated_comments_ids_xml
                .as_deref()
                .unwrap()
                .contains(&res.durable_id_hex)
        );

        let parsed =
            parse_comments_full(&res.updated_comments_xml, &res.updated_doc_xml, None).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].para_idx, Some(0));
        assert_eq!(
            parsed[0].anchored_text.as_deref(),
            Some("tropical circulation")
        );
    }

    #[test]
    fn creates_comments_ext_and_ids_from_scratch_and_supports_threaded_reply_and_resolve() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>First sentence here.</w:t></w:r></w:p></w:body></w:document>"#;

        let (res1, _) = add_comment_with_range_and_extensible(
            doc,
            None,
            None,
            None,
            None,
            &ParaSelector::Index(0),
            None,
            Some("First sentence"),
            "Parent comment.",
            "Reviewer 1",
            None,
            None,
            Some("2026-11-30T00:00:00Z"),
        )
        .unwrap();

        let ext1 = res1.updated_comments_ext_xml.as_deref().unwrap();
        let ids1 = res1.updated_comments_ids_xml.as_deref().unwrap();
        verify_well_formed_xml(ext1).unwrap();
        verify_well_formed_xml(ids1).unwrap();
        assert!(ext1.contains("<w15:commentsEx"));
        assert!(ext1.contains(&format!(r#"w15:paraId="{}""#, res1.para_id_hex)));
        assert!(ext1.contains(r#"w15:done="0""#));
        assert!(ids1.contains("<w16cid:commentsIds"));
        assert!(ids1.contains(&format!(r#"w16cid:durableId="{}""#, res1.durable_id_hex)));

        let (res2, _) = add_comment_with_range_and_extensible(
            &res1.updated_doc_xml,
            Some(&res1.updated_comments_xml),
            Some(ext1),
            Some(ids1),
            None,
            &ParaSelector::Index(0),
            None,
            Some("First sentence"),
            "Threaded reply.",
            "Author",
            None,
            Some("1"),
            Some("2026-11-30T01:00:00Z"),
        )
        .unwrap();

        let ext2 = res2.updated_comments_ext_xml.as_deref().unwrap();
        assert!(ext2.contains(&format!(r#"w15:paraIdParent="{}""#, res1.para_id_hex)));

        let (resolved_ext, changed) =
            resolve_comment(&res2.updated_comments_xml, ext2, "1", true).unwrap();
        assert!(changed);
        assert!(resolved_ext.contains(&format!(
            r#"w15:paraId="{}" w15:done="1""#,
            res1.para_id_hex
        )));

        // Idempotent when already resolved
        let (_, changed_again) =
            resolve_comment(&res2.updated_comments_xml, &resolved_ext, "1", true).unwrap();
        assert!(!changed_again);

        // Reopen back to done="0"
        let (reopened_ext, changed_reopen) =
            resolve_comment(&res2.updated_comments_xml, &resolved_ext, "1", false).unwrap();
        assert!(changed_reopen);
        assert!(reopened_ext.contains(&format!(
            r#"w15:paraId="{}" w15:done="0""#,
            res1.para_id_hex
        )));
    }

    #[test]
    fn extract_comment_anchors_handles_ranges_deletions_and_fallback() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
            r#"<w:body>"#,
            r#"<w:p><w:r><w:t>Lead </w:t></w:r><w:commentRangeStart w:id="1"/><w:r><w:t>kept</w:t></w:r><w:del><w:r><w:t>gone</w:t></w:r></w:del><w:r><w:t> text</w:t></w:r><w:commentRangeEnd w:id="1"/></w:p>"#,
            r#"<w:p><mc:AlternateContent><mc:Choice Requires="w14"><w:commentRangeStart w:id="2"/><w:r><w:t>choice</w:t></w:r><w:commentRangeEnd w:id="2"/></mc:Choice><mc:Fallback><w:commentRangeStart w:id="2"/><w:r><w:t>fallback</w:t></w:r><w:commentRangeEnd w:id="2"/></mc:Fallback></mc:AlternateContent></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let anchors = extract_comment_anchors(doc).unwrap();
        assert_eq!(anchors.get("1"), Some(&(0usize, "kept text".to_string())));
        assert_eq!(anchors.get("2"), Some(&(1usize, "choice".to_string())));
    }

    #[test]
    fn content_types_and_rels_idempotently_register_all_three_comment_parts() {
        let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
        let (ct1, changed1) = ensure_comments_in_content_types(ct).unwrap();
        assert!(changed1);
        assert!(ct1.contains("/word/comments.xml"));
        assert!(ct1.contains("/word/commentsExtended.xml"));
        assert!(ct1.contains("/word/commentsIds.xml"));
        let (ct2, changed2) = ensure_comments_in_content_types(&ct1).unwrap();
        assert!(!changed2);
        assert_eq!(ct1, ct2);

        // Partial existing (/word/comments.xml present, ext/ids missing)
        let partial_ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/word/comments.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml"/></Types>"#;
        let (ct3, changed3) = ensure_comments_in_content_types(partial_ct).unwrap();
        assert!(changed3);
        assert_eq!(ct3.matches("/word/comments.xml").count(), 1);
        assert!(ct3.contains("/word/commentsExtended.xml"));
        assert!(ct3.contains("/word/commentsIds.xml"));

        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;
        let (rels1, rchanged1) = ensure_comments_in_rels(rels).unwrap();
        assert!(rchanged1);
        assert!(rels1.contains(r#"Id="rId2""#));
        assert!(rels1.contains(r#"Target="comments.xml""#));
        assert!(rels1.contains(r#"Id="rId3""#));
        assert!(rels1.contains(r#"Target="commentsExtended.xml""#));
        assert!(rels1.contains(r#"Id="rId4""#));
        assert!(rels1.contains(r#"Target="commentsIds.xml""#));
        let (rels2, rchanged2) = ensure_comments_in_rels(&rels1).unwrap();
        assert!(!rchanged2);
        assert_eq!(rels1, rels2);
    }

    #[test]
    fn parse_comments_full_joins_resolved_and_parent_id_and_deletes_selectively() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Alpha beta gamma.</w:t></w:r></w:p><w:p><w:r><w:t>Second paragraph.</w:t></w:r></w:p></w:body></w:document>"#;

        // 1. Add parent comment (#1) on p0 ("Alpha")
        let (r1, _) = add_comment_with_range_and_extensible(
            doc,
            None,
            None,
            None,
            None,
            &ParaSelector::Index(0),
            None,
            Some("Alpha"),
            "Parent note",
            "Reviewer 1",
            None,
            None,
            Some("2026-12-01T00:00:00Z"),
        )
        .unwrap();

        // 2. Add reply (#2) to #1
        let (r2, _) = add_comment_with_range_and_extensible(
            &r1.updated_doc_xml,
            Some(&r1.updated_comments_xml),
            r1.updated_comments_ext_xml.as_deref(),
            r1.updated_comments_ids_xml.as_deref(),
            None,
            &ParaSelector::Index(0),
            None,
            Some("Alpha"),
            "Child reply",
            "Author",
            None,
            Some("1"),
            Some("2026-12-01T00:05:00Z"),
        )
        .unwrap();

        // 3. Add unrelated resolved comment (#3) on p1 ("Second")
        let (r3, _) = add_comment_with_range_and_extensible(
            &r2.updated_doc_xml,
            Some(&r2.updated_comments_xml),
            r2.updated_comments_ext_xml.as_deref(),
            r2.updated_comments_ids_xml.as_deref(),
            None,
            &ParaSelector::Index(1),
            None,
            Some("Second"),
            "Keep me",
            "Reviewer 2",
            None,
            None,
            Some("2026-12-01T00:10:00Z"),
        )
        .unwrap();
        let (ext3, _) = resolve_comment(
            &r3.updated_comments_xml,
            r3.updated_comments_ext_xml.as_deref().unwrap(),
            "3",
            true,
        )
        .unwrap();

        // parse_comments_full joins resolved + parent_id
        let full = parse_comments_full(&r3.updated_comments_xml, &r3.updated_doc_xml, Some(&ext3))
            .unwrap();
        assert_eq!(full.len(), 3);
        assert!(!full[0].resolved);
        assert_eq!(full[0].parent_id, None);
        assert!(!full[1].resolved);
        assert_eq!(full[1].parent_id.as_deref(), Some("1"));
        assert!(full[2].resolved);
        assert_eq!(full[2].parent_id, None);

        // Non-cascade delete of #1 reparents #2 cleanly (clears paraIdParent) and preserves #2 and #3
        let (del_single, _) = delete_comment_with_extensible(
            &r3.updated_doc_xml,
            &r3.updated_comments_xml,
            Some(&ext3),
            r3.updated_comments_ids_xml.as_deref(),
            None,
            "1",
            false,
        )
        .unwrap();
        assert_eq!(del_single.deleted_ids, vec!["1"]);
        assert_eq!(del_single.reparented_ids, vec!["2"]);
        assert_eq!(del_single.removed_doc_markers, 3);
        verify_well_formed_xml(&del_single.updated_doc_xml).unwrap();
        verify_well_formed_xml(&del_single.updated_comments_xml).unwrap();
        let ext_single = del_single.updated_comments_ext_xml.as_deref().unwrap();
        verify_well_formed_xml(ext_single).unwrap();
        let full_after_single = parse_comments_full(
            &del_single.updated_comments_xml,
            &del_single.updated_doc_xml,
            Some(ext_single),
        )
        .unwrap();
        assert_eq!(full_after_single.len(), 2);
        assert_eq!(full_after_single[0].id, "2");
        assert_eq!(full_after_single[0].parent_id, None);
        assert_eq!(full_after_single[1].id, "3");
        assert!(full_after_single[1].resolved);

        // Cascade delete of #1 on the original 3-comment doc removes both #1 and #2, keeping #3 intact
        let (del_cascade, _) = delete_comment_with_extensible(
            &r3.updated_doc_xml,
            &r3.updated_comments_xml,
            Some(&ext3),
            r3.updated_comments_ids_xml.as_deref(),
            None,
            "1",
            true,
        )
        .unwrap();
        assert_eq!(del_cascade.deleted_ids.len(), 2);
        assert!(del_cascade.deleted_ids.contains(&"1".to_string()));
        assert!(del_cascade.deleted_ids.contains(&"2".to_string()));
        verify_well_formed_xml(&del_cascade.updated_doc_xml).unwrap();
        verify_well_formed_xml(&del_cascade.updated_comments_xml).unwrap();
        let ext_casc = del_cascade.updated_comments_ext_xml.as_deref().unwrap();
        let ids_casc = del_cascade.updated_comments_ids_xml.as_deref().unwrap();
        verify_well_formed_xml(ext_casc).unwrap();
        verify_well_formed_xml(ids_casc).unwrap();
        assert!(!ext_casc.contains(&r1.para_id_hex));
        assert!(!ext_casc.contains(&r2.para_id_hex));
        assert!(ext_casc.contains(&r3.para_id_hex));
        assert!(!ids_casc.contains(&r1.durable_id_hex));
        assert!(!ids_casc.contains(&r2.durable_id_hex));
        assert!(ids_casc.contains(&r3.durable_id_hex));

        let full_after_casc = parse_comments_full(
            &del_cascade.updated_comments_xml,
            &del_cascade.updated_doc_xml,
            Some(ext_casc),
        )
        .unwrap();
        assert_eq!(full_after_casc.len(), 1);
        assert_eq!(full_after_casc[0].id, "3");
        assert_eq!(full_after_casc[0].anchored_text.as_deref(), Some("Second"));
    }

    #[test]
    fn adds_comment_spanning_multiple_paragraphs() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>First paragraph.</w:t></w:r></w:p><w:p><w:r><w:t>Second paragraph.</w:t></w:r></w:p></w:body></w:document>"#;
        let (res, _) = add_comment_with_range_and_extensible(
            doc,
            None,
            None,
            None,
            None,
            &ParaSelector::Index(0),
            Some(&ParaSelector::Index(1)),
            None,
            "Spans both paragraphs.",
            "Reviewer",
            None,
            None,
            Some("2026-12-01T00:00:00Z"),
        )
        .unwrap();

        verify_well_formed_xml(&res.updated_doc_xml).unwrap();
        assert_eq!(res.anchored_text, "First paragraph.\nSecond paragraph.");
        let parsed =
            parse_comments_full(&res.updated_comments_xml, &res.updated_doc_xml, None).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].para_idx, Some(0));
        assert_eq!(
            parsed[0].anchored_text.as_deref(),
            Some("First paragraph.Second paragraph.")
        );
        let p0_end = res.updated_doc_xml.find("</w:p>").unwrap();
        assert!(res.updated_doc_xml[..p0_end].contains(r#"<w:commentRangeStart w:id="1"/>"#));
        assert!(res.updated_doc_xml[p0_end..].contains(r#"<w:commentRangeEnd w:id="1"/>"#));
        assert!(res.updated_doc_xml[p0_end..].contains(r#"<w:commentReference w:id="1"/>"#));
    }

    #[test]
    fn exports_threaded_comments_in_md_csv_json_with_filters_and_multi_run_anchors() {
        // Build multi-run anchored paragraph + second paragraph directly, then add threads/replies.
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:commentRangeStart w:id="1"/><w:r><w:t xml:space="preserve">Cross-run </w:t></w:r><w:r><w:t>target | phrase</w:t></w:r><w:commentRangeEnd w:id="1"/><w:r><w:commentReference w:id="1"/></w:r></w:p>"#,
            r#"<w:p><w:commentRangeStart w:id="2"/><w:r><w:t>Resolved span</w:t></w:r><w:commentRangeEnd w:id="2"/><w:r><w:commentReference w:id="2"/></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let comments_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">"#,
            r#"<w:comment w:id="1" w:author="Reviewer 1" w:date="2026-12-01T10:00:00Z" w:initials="R1"><w:p w14:paraId="11111111"><w:r><w:t>Clarify units, please</w:t></w:r></w:p></w:comment>"#,
            r#"<w:comment w:id="2" w:author="Reviewer 2" w:date="2026-12-01T11:00:00Z" w:initials="R2"><w:p w14:paraId="22222222"><w:r><w:t>=SUM(A1:A2) fixed?</w:t></w:r></w:p></w:comment>"#,
            r#"<w:comment w:id="3" w:author="Author" w:date="2026-12-01T12:00:00Z" w:initials="AU"><w:p w14:paraId="33333333"><w:r><w:t>Updated in Revision 1.</w:t></w:r></w:p></w:comment>"#,
            r#"</w:comments>"#,
        );
        let comments_ext = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w15:commentsEx xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml">"#,
            r#"<w15:commentEx w15:paraId="11111111" w15:done="0"/>"#,
            r#"<w15:commentEx w15:paraId="22222222" w15:done="1"/>"#,
            r#"<w15:commentEx w15:paraId="33333333" w15:paraIdParent="11111111" w15:done="0"/>"#,
            r#"</w15:commentsEx>"#,
        );

        let md_rep = export_comments_threads(
            doc,
            Some(comments_xml),
            Some(comments_ext),
            &CommentExportOptions::default(),
        )
        .unwrap();
        assert_eq!(md_rep.total_threads, 2);
        assert_eq!(md_rep.total_comments, 3);
        assert_eq!(md_rep.unresolved_threads, 1);
        assert_eq!(md_rep.resolved_threads, 1);
        assert_eq!(md_rep.threads[0].location, "p0");
        assert_eq!(md_rep.threads[0].anchored_text, "Cross-run target | phrase");
        assert_eq!(md_rep.threads[0].replies.len(), 1);
        assert_eq!(md_rep.threads[0].replies[0].parent_id, "1");
        assert_eq!(md_rep.threads[0].replies[0].text, "Updated in Revision 1.");
        assert!(md_rep.rendered.contains(r"target \| phrase"));
        assert!(
            md_rep
                .rendered
                .contains("### Comment #1 (p0 — Reviewer 1, Open)")
        );
        assert!(md_rep.rendered.contains("**Author** [#3]"));

        let csv_rep = export_comments_threads(
            doc,
            Some(comments_xml),
            Some(comments_ext),
            &CommentExportOptions {
                format: CommentExportFormat::Csv,
                include_resolved: true,
                author: None,
            },
        )
        .unwrap();
        assert!(
            csv_rep
                .rendered
                .starts_with("thread_id,location,para_idx,reviewer,")
        );
        assert!(csv_rep.rendered.contains(r#""Clarify units, please""#));
        assert!(csv_rep.rendered.contains("'=SUM(A1:A2) fixed?"));

        let open_only = export_comments_threads(
            doc,
            Some(comments_xml),
            Some(comments_ext),
            &CommentExportOptions {
                format: CommentExportFormat::Json,
                include_resolved: false,
                author: Some("reviewer 1".to_string()),
            },
        )
        .unwrap();
        assert_eq!(open_only.total_threads, 1);
        assert_eq!(open_only.threads[0].id, "1");
        assert!(open_only.rendered.starts_with('['));
        assert!(open_only.rendered.ends_with(']'));
        assert!(open_only.rendered.contains(r#""location": "p0""#));
        assert!(open_only.rendered.contains(r#""parent_id": "1""#));
        assert!(
            open_only
                .rendered
                .contains(r#""text": "Updated in Revision 1.""#)
        );
    }

    #[test]
    fn parse_comments_full_falls_back_to_comment_reference_for_para_idx() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><w:body>"#,
            r#"<w:p><mc:AlternateContent><mc:Choice Requires="w14"><w:commentRangeStart w:id="1"/><w:r><w:t>Paired span</w:t></w:r><w:commentRangeEnd w:id="1"/><w:r><w:commentReference w:id="1"/></w:r></mc:Choice><mc:Fallback><w:r><w:commentReference w:id="2"/></w:r></mc:Fallback></mc:AlternateContent></w:p>"#,
            r#"<w:p><w:r><w:t>Paragraph-level ref only</w:t></w:r><w:r><w:commentReference w:id="2"/></w:r></w:p>"#,
            r#"<w:p><w:commentRangeStart w:id="3"/><w:r><w:t>Unclosed range only</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let comments_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:comment w:id="1" w:author="R1" w:date="2026-12-01T10:00:00Z"><w:p><w:r><w:t>Paired</w:t></w:r></w:p></w:comment>"#,
            r#"<w:comment w:id="2" w:author="R2" w:date="2026-12-01T10:01:00Z"><w:p><w:r><w:t>Ref only</w:t></w:r></w:p></w:comment>"#,
            r#"<w:comment w:id="3" w:author="R3" w:date="2026-12-01T10:02:00Z"><w:p><w:r><w:t>Unclosed</w:t></w:r></w:p></w:comment>"#,
            r#"</w:comments>"#,
        );

        let parsed = parse_comments_full(comments_xml, doc, None).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].para_idx, Some(0));
        assert_eq!(parsed[0].anchored_text.as_deref(), Some("Paired span"));
        assert_eq!(parsed[1].para_idx, Some(1));
        assert_eq!(parsed[1].anchored_text, None);
        assert_eq!(parsed[2].para_idx, Some(2));
        assert_eq!(parsed[2].anchored_text, None);

        let rep = export_comments_threads(
            doc,
            Some(comments_xml),
            None,
            &CommentExportOptions::default(),
        )
        .unwrap();
        assert_eq!(rep.threads[1].para_idx, Some(1));
        assert_eq!(rep.threads[1].location, "p1");
    }

    #[test]
    fn resolve_comment_cascades_across_nested_replies_and_reopens_cleanly() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Thread A and Thread B.</w:t></w:r></w:p></w:body></w:document>"#;

        let (r1, _) = add_comment_with_range_and_extensible(
            doc,
            None,
            None,
            None,
            None,
            &ParaSelector::Index(0),
            None,
            Some("Thread A"),
            "Root comment",
            "Reviewer 1",
            None,
            None,
            Some("2026-12-01T00:00:00Z"),
        )
        .unwrap();
        let (r2, _) = add_comment_with_range_and_extensible(
            &r1.updated_doc_xml,
            Some(&r1.updated_comments_xml),
            r1.updated_comments_ext_xml.as_deref(),
            r1.updated_comments_ids_xml.as_deref(),
            None,
            &ParaSelector::Index(0),
            None,
            Some("Thread A"),
            "Reply 1",
            "Author",
            None,
            Some("1"),
            Some("2026-12-01T00:01:00Z"),
        )
        .unwrap();
        let (r3, _) = add_comment_with_range_and_extensible(
            &r2.updated_doc_xml,
            Some(&r2.updated_comments_xml),
            r2.updated_comments_ext_xml.as_deref(),
            r2.updated_comments_ids_xml.as_deref(),
            None,
            &ParaSelector::Index(0),
            None,
            Some("Thread A"),
            "Nested reply 2",
            "Reviewer 1",
            None,
            Some("2"),
            Some("2026-12-01T00:02:00Z"),
        )
        .unwrap();
        let (r4, _) = add_comment_with_range_and_extensible(
            &r3.updated_doc_xml,
            Some(&r3.updated_comments_xml),
            r3.updated_comments_ext_xml.as_deref(),
            r3.updated_comments_ids_xml.as_deref(),
            None,
            &ParaSelector::Index(0),
            None,
            Some("Thread B"),
            "Unrelated root",
            "Reviewer 2",
            None,
            None,
            Some("2026-12-01T00:03:00Z"),
        )
        .unwrap();

        let ext4 = r4.updated_comments_ext_xml.as_deref().unwrap();
        let (resolved_ext, changed) =
            resolve_comment(&r4.updated_comments_xml, ext4, "1", true).unwrap();
        assert!(changed);
        verify_well_formed_xml(&resolved_ext).unwrap();

        let parsed = parse_comments_full(
            &r4.updated_comments_xml,
            &r4.updated_doc_xml,
            Some(&resolved_ext),
        )
        .unwrap();
        assert!(parsed[0].resolved);
        assert!(parsed[1].resolved);
        assert!(parsed[2].resolved);
        assert!(!parsed[3].resolved);

        // Idempotent when root and all descendants are already resolved.
        let (_, changed_again) =
            resolve_comment(&r4.updated_comments_xml, &resolved_ext, "1", true).unwrap();
        assert!(!changed_again);

        // Reopen root cascades back to done="0" across all replies.
        let (reopened_ext, reopened) =
            resolve_comment(&r4.updated_comments_xml, &resolved_ext, "1", false).unwrap();
        assert!(reopened);
        let parsed_reopened = parse_comments_full(
            &r4.updated_comments_xml,
            &r4.updated_doc_xml,
            Some(&reopened_ext),
        )
        .unwrap();
        assert!(!parsed_reopened[0].resolved);
        assert!(!parsed_reopened[1].resolved);
        assert!(!parsed_reopened[2].resolved);
    }

    #[test]
    fn syncs_comments_extensible_on_add_and_delete_when_present() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>First and second.</w:t></w:r></w:p></w:body></w:document>"#;
        let extensible_init = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w16cex:commentsExtensible xmlns:w16cex="http://schemas.microsoft.com/office/word/2018/wordml/cex" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w16cex"/>"#;

        let (r1, cex1) = add_comment_with_range_and_extensible(
            doc,
            None,
            None,
            None,
            Some(extensible_init),
            &ParaSelector::Index(0),
            None,
            Some("First"),
            "Parent",
            "Reviewer 1",
            None,
            None,
            Some("2026-12-01T10:00:00Z"),
        )
        .unwrap();
        let cex1 = cex1.unwrap();
        verify_well_formed_xml(&cex1).unwrap();
        assert!(cex1.contains(&format!(
            r#"w16cex:durableId="{}" w16cex:dateUtc="2026-12-01T10:00:00Z""#,
            r1.durable_id_hex
        )));

        let (r2, cex2) = add_comment_with_range_and_extensible(
            &r1.updated_doc_xml,
            Some(&r1.updated_comments_xml),
            r1.updated_comments_ext_xml.as_deref(),
            r1.updated_comments_ids_xml.as_deref(),
            Some(&cex1),
            &ParaSelector::Index(0),
            None,
            Some("First"),
            "Reply",
            "Author",
            None,
            Some("1"),
            Some("2026-12-01T11:00:00Z"),
        )
        .unwrap();
        let cex2 = cex2.unwrap();

        let (r3, cex3) = add_comment_with_range_and_extensible(
            &r2.updated_doc_xml,
            Some(&r2.updated_comments_xml),
            r2.updated_comments_ext_xml.as_deref(),
            r2.updated_comments_ids_xml.as_deref(),
            Some(&cex2),
            &ParaSelector::Index(0),
            None,
            Some("second"),
            "Keep me",
            "Reviewer 2",
            None,
            None,
            Some("2026-12-01T12:00:00Z"),
        )
        .unwrap();
        let cex3 = cex3.unwrap();
        verify_well_formed_xml(&cex3).unwrap();
        assert!(cex3.contains(&r1.durable_id_hex));
        assert!(cex3.contains(&r2.durable_id_hex));
        assert!(cex3.contains(&r3.durable_id_hex));

        // Cascade delete of #1 removes #1 and #2 from commentsExtensible.xml, preserving #3.
        let (del_res, cex_after) = delete_comment_with_extensible(
            &r3.updated_doc_xml,
            &r3.updated_comments_xml,
            r3.updated_comments_ext_xml.as_deref(),
            r3.updated_comments_ids_xml.as_deref(),
            Some(&cex3),
            "1",
            true,
        )
        .unwrap();
        assert_eq!(del_res.deleted_ids.len(), 2);
        let cex_after = cex_after.unwrap();
        verify_well_formed_xml(&cex_after).unwrap();
        assert!(!cex_after.contains(&r1.durable_id_hex));
        assert!(!cex_after.contains(&r2.durable_id_hex));
        assert!(cex_after.contains(&r3.durable_id_hex));
    }

    #[test]
    fn comment_on_end_entirety_and_first_run_of_ins_produces_balanced_xml() {
        // 1. Comment at the end of a <w:ins> run.
        let doc_end = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:ins w:id="1" w:author="Alice" w:date="2026-12-01T00:00:00Z"><w:r><w:t>say hello</w:t></w:r></w:ins></w:p></w:body></w:document>"#;
        let (res_end, _) = add_comment_with_range_and_extensible(
            doc_end,
            None,
            None,
            None,
            None,
            &ParaSelector::Index(0),
            None,
            Some("hello"),
            "At end of ins",
            "Reviewer",
            None,
            None,
            Some("2026-12-02T00:00:00Z"),
        )
        .unwrap();
        verify_well_formed_xml(&res_end.updated_doc_xml).unwrap();
        let idx_end = DocumentIndex::parse(&res_end.updated_doc_xml).unwrap();
        assert_eq!(idx_end.paragraphs[0].final_text, "say hello");
        let parsed_end = parse_comments_full(
            &res_end.updated_comments_xml,
            &res_end.updated_doc_xml,
            None,
        )
        .unwrap();
        assert_eq!(parsed_end[0].anchored_text.as_deref(), Some("hello"));

        // 2. Comment covering the entirety of a <w:ins>.
        let doc_full = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:ins w:id="1" w:author="Alice" w:date="2026-12-01T00:00:00Z"><w:r><w:t>hello</w:t></w:r></w:ins></w:p></w:body></w:document>"#;
        let (res_full, _) = add_comment_with_range_and_extensible(
            doc_full,
            None,
            None,
            None,
            None,
            &ParaSelector::Index(0),
            None,
            Some("hello"),
            "Entire ins",
            "Reviewer",
            None,
            None,
            Some("2026-12-02T00:00:00Z"),
        )
        .unwrap();
        verify_well_formed_xml(&res_full.updated_doc_xml).unwrap();
        let idx_full = DocumentIndex::parse(&res_full.updated_doc_xml).unwrap();
        assert_eq!(idx_full.paragraphs[0].final_text, "hello");
        assert_eq!(idx_full.revision_stats.ins_count, 1);

        // 3. Comment on the first run of a multi-run <w:ins>.
        let doc_multi = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:ins w:id="1" w:author="Alice" w:date="2026-12-01T00:00:00Z"><w:r><w:t xml:space="preserve">first run </w:t></w:r><w:r><w:t>second run</w:t></w:r></w:ins></w:p></w:body></w:document>"#;
        let (res_multi, _) = add_comment_with_range_and_extensible(
            doc_multi,
            None,
            None,
            None,
            None,
            &ParaSelector::Index(0),
            None,
            Some("first run "),
            "First run only",
            "Reviewer",
            None,
            None,
            Some("2026-12-02T00:00:00Z"),
        )
        .unwrap();
        verify_well_formed_xml(&res_multi.updated_doc_xml).unwrap();
        let idx_multi = DocumentIndex::parse(&res_multi.updated_doc_xml).unwrap();
        assert_eq!(idx_multi.paragraphs[0].final_text, "first run second run");
        assert_eq!(idx_multi.revision_stats.ins_count, 2);
        let parsed_multi = parse_comments_full(
            &res_multi.updated_comments_xml,
            &res_multi.updated_doc_xml,
            None,
        )
        .unwrap();
        assert_eq!(parsed_multi[0].anchored_text.as_deref(), Some("first run "));
    }

    #[test]
    fn add_comment_preserves_multi_run_formatting() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p>"#,
            r#"<w:r><w:t xml:space="preserve">See </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:i/></w:rPr><w:t xml:space="preserve"> italic</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/></w:rPr><w:t xml:space="preserve"> mono</w:t></w:r>"#,
            r#"</w:p>"#,
            r#"<w:p><w:ins w:id="3" w:author="Alice" w:date="2026-12-01T00:00:00Z">"#,
            r#"<w:r><w:t xml:space="preserve">See </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>*</w:t></w:r>"#,
            r#"</w:ins></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let (r0, _) = add_comment_with_range_and_extensible(
            doc,
            None,
            None,
            None,
            None,
            &ParaSelector::Index(0),
            None,
            Some("ee bold italic2 mo"),
            "Check multi-run style",
            "Reviewer",
            None,
            None,
            Some("2026-12-02T00:00:00Z"),
        )
        .unwrap();
        verify_well_formed_xml(&r0.updated_doc_xml).unwrap();
        assert_eq!(r0.anchored_text, "ee bold italic2 mo");
        assert!(
            r0.updated_doc_xml
                .contains(r#"<w:r><w:t>S</w:t></w:r><w:commentRangeStart"#)
        );
        assert!(
            r0.updated_doc_xml
                .contains(r#"<w:r><w:t xml:space="preserve">ee </w:t></w:r>"#)
        );
        assert!(
            r0.updated_doc_xml
                .contains(r#"<w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r>"#)
        );
        assert!(r0.updated_doc_xml.contains(
            r#"<w:r><w:rPr><w:i/></w:rPr><w:t xml:space="preserve"> italic</w:t></w:r>"#
        ));
        assert!(r0.updated_doc_xml.contains(
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r>"#
        ));
        assert!(r0.updated_doc_xml.contains(r#"<w:r><w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/></w:rPr><w:t xml:space="preserve"> mo</w:t></w:r><w:commentRangeEnd"#));
        assert!(r0.updated_doc_xml.contains(r#"<w:r><w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/></w:rPr><w:t>no</w:t></w:r>"#));

        let (r1, _) = add_comment_with_range_and_extensible(
            &r0.updated_doc_xml,
            Some(&r0.updated_comments_xml),
            r0.updated_comments_ext_xml.as_deref(),
            r0.updated_comments_ids_xml.as_deref(),
            None,
            &ParaSelector::Index(1),
            None,
            Some("See bold*"),
            "Check ins style",
            "Reviewer",
            None,
            None,
            Some("2026-12-02T00:00:00Z"),
        )
        .unwrap();
        crate::track::assert_clean_ins_xml(&r1.updated_doc_xml, "comments_multi_ins");
        let parsed =
            parse_comments_full(&r1.updated_comments_xml, &r1.updated_doc_xml, None).unwrap();
        assert_eq!(
            parsed[0].anchored_text.as_deref(),
            Some("ee bold italic2 mo")
        );
        assert_eq!(parsed[1].anchored_text.as_deref(), Some("See bold*"));
    }

    #[test]
    fn multi_paragraph_comment_range_rejects_cross_story_and_allows_same_story() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><w:body>"#,
            r#"<w:p><w:r><w:t>BodyHost</w:t></w:r><w:r><w:drawing><wps:txbx><w:txbxContent><w:p><w:r><w:t>BoxA</w:t></w:r></w:p></w:txbxContent></wps:txbx></w:drawing></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>BodyTail</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:drawing><wps:txbx><w:txbxContent><w:p><w:r><w:t>BoxB1</w:t></w:r></w:p><w:p><w:r><w:t>BoxB2</w:t></w:r></w:p></w:txbxContent></wps:txbx></w:drawing></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        // p0: BodyHost (body), p1: BoxA (tb 0), p2: BodyTail (body), p3: <p> hosting BoxB (body), p4: BoxB1 (tb 1), p5: BoxB2 (tb 1)
        let add_span = |start: usize, end: usize| {
            add_comment_with_range_and_extensible(
                doc,
                None,
                None,
                None,
                None,
                &ParaSelector::Index(start),
                Some(&ParaSelector::Index(end)),
                None,
                "Range comment",
                "Alice",
                Some("A"),
                None,
                Some("2026-01-01T00:00:00Z"),
            )
        };

        // Cross-story: body host -> nested textbox
        assert!(matches!(add_span(0, 1), Err(ReviewError::Edit(_))));
        // Cross-story: textbox -> body
        assert!(matches!(add_span(1, 2), Err(ReviewError::Edit(_))));
        // Cross-story: textbox A -> textbox B
        assert!(matches!(add_span(1, 4), Err(ReviewError::Edit(_))));

        // Same-story: body -> body
        let (body_ok, _) = add_span(0, 2).unwrap();
        verify_well_formed_xml(&body_ok.updated_doc_xml).unwrap();

        // Same-story: textbox B para 1 -> textbox B para 2
        let (tb_ok, _) = add_span(4, 5).unwrap();
        verify_well_formed_xml(&tb_ok.updated_doc_xml).unwrap();
    }
}
