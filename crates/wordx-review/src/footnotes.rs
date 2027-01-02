use std::collections::HashMap;

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, escape_xml_attr, escape_xml_text,
    extract_editable_clusters_with_context, space_preserve_attr, verify_well_formed_xml,
};

use crate::ReviewError;
use crate::comments::{insert_before_closing_or_expand, sync_root_xmlns_and_ignorable};
use crate::edit::{ParaSelector, resolve_paragraph};

const FOOTNOTES_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes";
const FOOTNOTES_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.footnotes+xml";
const ENDNOTES_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/endnotes";
const ENDNOTES_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.endnotes+xml";

/// Distinguishes footnotes (`word/footnotes.xml`) from endnotes (`word/endnotes.xml`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NoteKind {
    Footnote,
    Endnote,
}

impl NoteKind {
    pub fn parse(raw: &str) -> Result<Self, ReviewError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "footnote" | "footnotes" => Ok(NoteKind::Footnote),
            "endnote" | "endnotes" => Ok(NoteKind::Endnote),
            other => Err(ReviewError::Edit(format!(
                "unsupported note kind '{other}' (expected footnote or endnote)"
            ))),
        }
    }

    pub fn opposite(self) -> Self {
        match self {
            NoteKind::Footnote => NoteKind::Endnote,
            NoteKind::Endnote => NoteKind::Footnote,
        }
    }

    pub fn part_path(self) -> &'static str {
        match self {
            NoteKind::Footnote => "word/footnotes.xml",
            NoteKind::Endnote => "word/endnotes.xml",
        }
    }

    pub fn rel_target(self) -> &'static str {
        match self {
            NoteKind::Footnote => "footnotes.xml",
            NoteKind::Endnote => "endnotes.xml",
        }
    }

    pub fn rel_type(self) -> &'static str {
        match self {
            NoteKind::Footnote => FOOTNOTES_REL_TYPE,
            NoteKind::Endnote => ENDNOTES_REL_TYPE,
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            NoteKind::Footnote => FOOTNOTES_CONTENT_TYPE,
            NoteKind::Endnote => ENDNOTES_CONTENT_TYPE,
        }
    }

    fn root_tag(self) -> &'static str {
        match self {
            NoteKind::Footnote => "w:footnotes",
            NoteKind::Endnote => "w:endnotes",
        }
    }

    fn note_tag(self) -> &'static str {
        match self {
            NoteKind::Footnote => "w:footnote",
            NoteKind::Endnote => "w:endnote",
        }
    }

    fn ref_tag(self) -> &'static str {
        match self {
            NoteKind::Footnote => "w:footnoteReference",
            NoteKind::Endnote => "w:endnoteReference",
        }
    }

    fn mark_tag(self) -> &'static str {
        match self {
            NoteKind::Footnote => "w:footnoteRef",
            NoteKind::Endnote => "w:endnoteRef",
        }
    }

    fn ref_style(self) -> &'static str {
        match self {
            NoteKind::Footnote => "FootnoteReference",
            NoteKind::Endnote => "EndnoteReference",
        }
    }

    fn para_style(self) -> &'static str {
        match self {
            NoteKind::Footnote => "FootnoteText",
            NoteKind::Endnote => "EndnoteText",
        }
    }
}

/// A single user footnote or endnote parsed from `word/footnotes.xml` / `word/endnotes.xml`
/// and matched to its reference paragraph in `word/document.xml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteItem {
    pub id: u64,
    pub kind: NoteKind,
    pub text: String,
    #[serde(default)]
    pub para_idx: Option<usize>,
}

/// Output returned after inserting a footnote or endnote.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddNoteResult {
    pub id: u64,
    pub kind: NoteKind,
    pub para_idx: usize,
    pub updated_doc_xml: String,
    pub updated_notes_xml: String,
}

/// Output returned by [`add_note_into_patches`] containing the updated notes XML payload
/// while document note-reference patches are appended into a caller-supplied [`PatchSet`].
#[derive(Debug, Clone)]
pub struct AddNotePatchResult {
    pub id: u64,
    pub kind: NoteKind,
    pub para_idx: usize,
    pub updated_notes_xml: String,
}

/// Mapping for a single migrated footnote/endnote ID (`old_id -> new_id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConvertedNoteMapping {
    pub old_id: u64,
    pub new_id: u64,
    #[serde(default)]
    pub para_idx: Option<usize>,
}

/// Output returned by `convert_note` after migrating footnotes <-> endnotes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConvertNotesResult {
    pub from_kind: NoteKind,
    pub to_kind: NoteKind,
    pub converted: Vec<ConvertedNoteMapping>,
    pub updated_doc_xml: String,
    pub updated_source_notes_xml: String,
    pub updated_dest_notes_xml: String,
}

#[derive(Default)]
struct NoteSkipGuard {
    fallback_depth: usize,
    del_depth: usize,
    pr_change_depth: usize,
}

impl NoteSkipGuard {
    fn is_skipping(&self) -> bool {
        self.fallback_depth > 0 || self.del_depth > 0 || self.pr_change_depth > 0
    }

    fn on_start(&mut self, qn: &str) -> bool {
        if qn == "mc:Fallback" {
            self.fallback_depth += 1;
            return true;
        }
        if self.fallback_depth > 0 {
            return true;
        }
        if matches!(qn, "w:del" | "w:moveFrom") {
            self.del_depth += 1;
            return true;
        }
        if self.del_depth > 0 {
            return true;
        }
        if matches!(qn, "w:pPrChange" | "w:rPrChange") {
            self.pr_change_depth += 1;
            return true;
        }
        self.pr_change_depth > 0
    }

    fn on_end(&mut self, qn: &str) -> bool {
        if qn == "mc:Fallback" {
            self.fallback_depth = self.fallback_depth.saturating_sub(1);
            return true;
        }
        if self.fallback_depth > 0 {
            return true;
        }
        if matches!(qn, "w:del" | "w:moveFrom") {
            self.del_depth = self.del_depth.saturating_sub(1);
            return true;
        }
        if self.del_depth > 0 {
            return true;
        }
        if matches!(qn, "w:pPrChange" | "w:rPrChange") {
            self.pr_change_depth = self.pr_change_depth.saturating_sub(1);
            return true;
        }
        self.pr_change_depth > 0
    }
}

/// Lists all non-separator footnotes or endnotes alongside the paragraph index
/// where each note is referenced in `word/document.xml`.
pub fn list_notes(
    notes_xml: &str,
    doc_xml: &str,
    kind: NoteKind,
) -> Result<Vec<NoteItem>, ReviewError> {
    let ref_map = extract_note_ref_paragraphs(doc_xml, kind)?;
    let note_tag = kind.note_tag();

    let mut reader = Reader::from_str(notes_xml);
    reader.config_mut().trim_text(false);

    let mut items = Vec::new();
    let mut current_id: Option<u64> = None;
    let mut skip_note = false;
    let mut current_text = String::new();
    let mut in_t = false;
    let mut guard = NoteSkipGuard::default();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if tag == note_tag && !guard.is_skipping() {
                    let mut id_val: Option<i64> = None;
                    let mut is_separator = false;
                    for attr in e.attributes().flatten() {
                        let val = wordx_span::decode_attr_lossy(&attr);
                        match attr.key.as_ref() {
                            "w:id" => {
                                id_val = val.trim().parse::<i64>().ok();
                            }
                            "w:type" => {
                                is_separator = matches!(
                                    val.trim(),
                                    "separator" | "continuationSeparator" | "continuationNotice"
                                );
                            }
                            _ => {}
                        }
                    }
                    if is_separator || id_val.is_none_or(|v| v <= 0) {
                        skip_note = true;
                        current_id = None;
                    } else {
                        skip_note = false;
                        current_id = id_val.map(|v| v as u64);
                        current_text.clear();
                    }
                    continue;
                }
                if guard.on_start(tag) {
                    continue;
                }
                if !skip_note && current_id.is_some() {
                    match tag {
                        "w:t" => in_t = true,
                        "w:p" if !current_text.is_empty() && !current_text.ends_with('\n') => {
                            current_text.push('\n');
                        }
                        _ => {}
                    }
                }
            }
            Ok(Event::Empty(ref e)) => {
                if guard.is_skipping() {
                    continue;
                }
                if !skip_note
                    && current_id.is_some()
                    && matches!(e.name().as_ref(), "w:br" | "w:cr")
                {
                    current_text.push('\n');
                }
            }
            Ok(Event::Text(ref e))
                if in_t && !skip_note && current_id.is_some() && !guard.is_skipping() =>
            {
                current_text.push_str(&e.xml10_content());
            }
            Ok(Event::GeneralRef(ref e))
                if in_t && !skip_note && current_id.is_some() && !guard.is_skipping() =>
            {
                if let Ok(t) = wordx_span::decode_general_ref(e) {
                    current_text.push_str(&t);
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if tag == note_tag && guard.fallback_depth == 0 {
                    if !skip_note && let Some(id) = current_id.take() {
                        items.push(NoteItem {
                            id,
                            kind,
                            text: current_text.trim().to_string(),
                            para_idx: ref_map.get(&id).copied(),
                        });
                    }
                    skip_note = false;
                    current_text.clear();
                    guard.del_depth = 0;
                    guard.pr_change_depth = 0;
                    in_t = false;
                    continue;
                }
                if guard.on_end(tag) {
                    continue;
                }
                if tag == "w:t" {
                    in_t = false;
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    Ok(items)
}

/// Computes the highest existing footnote or endnote `w:id` across `doc_xml` and
/// optional `existing_notes_xml`.
pub fn max_note_id(
    doc_xml: &str,
    existing_notes_xml: Option<&str>,
    kind: NoteKind,
) -> Result<u64, ReviewError> {
    let mut max_id = max_note_id_in_doc(doc_xml, kind)?;
    if let Some(notes_xml) = existing_notes_xml {
        max_id = max_id.max(max_note_id_in_notes(notes_xml, kind)?);
    }
    Ok(max_id)
}

/// Appends a footnote or endnote reference patch into `patches` without reparsing `doc_xml`,
/// returning the updated notes XML payload and allocated note ID.
#[allow(clippy::too_many_arguments)]
pub fn add_note_into_patches(
    doc_xml: &str,
    index: &DocumentIndex,
    existing_notes_xml: Option<&str>,
    selector: &ParaSelector,
    after_text: Option<&str>,
    note_text: &str,
    kind: NoteKind,
    patches: &mut PatchSet,
    next_note_id: Option<&mut u64>,
) -> Result<AddNotePatchResult, ReviewError> {
    if note_text.trim().is_empty() {
        return Err(ReviewError::Edit("note text cannot be empty".into()));
    }

    let para = resolve_paragraph(index, selector)?;

    let note_id = match next_note_id.as_deref() {
        Some(&next) => next.max(1),
        None => max_note_id(doc_xml, existing_notes_xml, kind)? + 1,
    };

    let ref_run = format!(
        r#"<w:r><w:rPr><w:rStyle w:val="{}"/></w:rPr><{} w:id="{note_id}"/></w:r>"#,
        kind.ref_style(),
        kind.ref_tag()
    );

    let mut local_patches = PatchSet::new();
    if let Some(needle) = after_text.filter(|s| !s.is_empty()) {
        let clusters = extract_editable_clusters_with_context(
            doc_xml,
            para.span,
            false,
            index.incoming_complex_fields(para.span.start),
        )?;
        let mut matched = None;
        for c in &clusters {
            if let Some(pos) = c.combined_text.find(needle) {
                matched = Some((c, pos + needle.len()));
                break;
            }
        }
        let (cluster, m_end) = matched.ok_or_else(|| {
            ReviewError::Edit(format!(
                "anchor text '{needle}' not found in p{}",
                para.index
            ))
        })?;

        let mut acc = 0usize;
        let mut run_offsets = Vec::with_capacity(cluster.runs.len());
        for r in &cluster.runs {
            let next = acc + r.text.len();
            run_offsets.push((acc, next));
            acc = next;
        }
        let last_idx = run_offsets
            .iter()
            .rposition(|(s, _)| *s < m_end)
            .ok_or_else(|| ReviewError::Edit("failed to resolve run for after_text".into()))?;
        let target_run = &cluster.runs[last_idx];
        let (run_start_off, run_end_off) = run_offsets[last_idx];

        let before = &cluster.combined_text[run_start_off..m_end];
        let after = &cluster.combined_text[m_end..run_end_off];
        let rpr = target_run.rpr_xml.as_deref().unwrap_or("");

        let mut rebuilt = String::new();
        if !before.is_empty() {
            rebuilt.push_str(&format!(
                "<w:r>{rpr}<w:t{}>{}</w:t></w:r>",
                space_preserve_attr(before),
                escape_xml_text(before)
            ));
        }
        rebuilt.push_str(&ref_run);
        if !after.is_empty() {
            rebuilt.push_str(&format!(
                "<w:r>{rpr}<w:t{}>{}</w:t></w:r>",
                space_preserve_attr(after),
                escape_xml_text(after)
            ));
        }
        local_patches.replace(target_run.run_span, rebuilt);
    } else {
        let p_xml = para.span.slice(doc_xml);
        if let Some(rel_close) = p_xml.rfind("</w:p>") {
            local_patches.insert_at(para.span.start + rel_close, ref_run);
        } else if let Some(self_close) = p_xml.rfind("/>") {
            local_patches.replace(
                ByteSpan {
                    start: para.span.start + self_close,
                    end: para.span.start + self_close + 2,
                },
                format!(">{ref_run}</w:p>"),
            );
        } else {
            return Err(ReviewError::Xml("malformed <w:p> element".into()));
        }
    }

    let note_el = build_note_element(note_id, note_text, kind);

    let updated_notes_xml = if let Some(notes_xml) = existing_notes_xml {
        let close_tag = format!("</{}>", kind.root_tag());
        let open_prefix = format!("<{}", kind.root_tag());
        insert_before_closing_or_expand(
            notes_xml,
            &close_tag,
            &open_prefix,
            &note_el,
            kind.part_path(),
        )?
    } else {
        let root = kind.root_tag();
        let note_tag = kind.note_tag();
        let created = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<{root} xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><{note_tag} w:type="separator" w:id="-1"><w:p><w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:separator/></w:r></w:p></{note_tag}><{note_tag} w:type="continuationSeparator" w:id="0"><w:p><w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:continuationSeparator/></w:r></w:p></{note_tag}>{note_el}</{root}>"#
        );
        verify_well_formed_xml(&created)?;
        DocumentIndex::parse(&created)?;
        created
    };

    patches.extend(local_patches);
    if let Some(counter) = next_note_id {
        *counter = note_id + 1;
    }

    Ok(AddNotePatchResult {
        id: note_id,
        kind,
        para_idx: para.index,
        updated_notes_xml,
    })
}

/// Inserts a new footnote or endnote reference into `word/document.xml` (optionally
/// immediately after `after_text` within the selected paragraph) and appends the note
/// body into `word/footnotes.xml` or `word/endnotes.xml` (creating it from scratch with
/// standard OOXML separator entries if `existing_notes_xml` is `None`).
pub fn add_note(
    doc_xml: &str,
    existing_notes_xml: Option<&str>,
    selector: &ParaSelector,
    after_text: Option<&str>,
    note_text: &str,
    kind: NoteKind,
) -> Result<AddNoteResult, ReviewError> {
    if note_text.trim().is_empty() {
        return Err(ReviewError::Edit("note text cannot be empty".into()));
    }

    let index = DocumentIndex::parse(doc_xml)?;
    let mut doc_patches = PatchSet::new();
    let res = add_note_into_patches(
        doc_xml,
        &index,
        existing_notes_xml,
        selector,
        after_text,
        note_text,
        kind,
        &mut doc_patches,
        None,
    )?;
    let updated_doc_xml = doc_patches.apply(doc_xml)?;

    Ok(AddNoteResult {
        id: res.id,
        kind: res.kind,
        para_idx: res.para_idx,
        updated_doc_xml,
        updated_notes_xml: res.updated_notes_xml,
    })
}

/// Deletes a footnote or endnote (`w:id="id"`) from both `word/document.xml`
/// and `word/footnotes.xml` / `word/endnotes.xml` via surgical `PatchSet`.
/// Refuses deletion if live citations exist inside the note (`allow_citation_delete = false`).
pub fn delete_note(
    doc_xml: &str,
    notes_xml: &str,
    id: u64,
    kind: NoteKind,
) -> Result<(String, String), ReviewError> {
    delete_note_with_opts(doc_xml, notes_xml, id, kind, false)
}

/// Deletes a footnote or endnote (`w:id="id"`) with explicit `allow_citation_delete` guard.
pub fn delete_note_with_opts(
    doc_xml: &str,
    notes_xml: &str,
    id: u64,
    kind: NoteKind,
    allow_citation_delete: bool,
) -> Result<(String, String), ReviewError> {
    if id == 0 {
        return Err(ReviewError::Edit(format!(
            "refusing to delete {:?} separator note (w:id <= 0)",
            kind
        )));
    }
    let id_str = id.to_string();
    let (updated_notes_xml, removed_from_notes) =
        delete_note_body(notes_xml, &id_str, kind, allow_citation_delete)?;
    let (updated_doc_xml, removed_from_doc) = delete_note_refs_in_doc(doc_xml, &id_str, kind)?;

    if !removed_from_notes && !removed_from_doc {
        return Err(ReviewError::Edit(format!(
            "{:?} w:id='{id}' not found in document or notes XML",
            kind
        )));
    }

    Ok((updated_doc_xml, updated_notes_xml))
}

struct ExtractedSourceNote {
    id: u64,
    full_span: ByteSpan,
    inner_xml: String,
}

fn extract_source_notes_for_convert(
    notes_xml: &str,
    kind: NoteKind,
) -> Result<Vec<ExtractedSourceNote>, ReviewError> {
    let note_tag = kind.note_tag();
    let mut reader = Reader::from_str(notes_xml);
    reader.config_mut().trim_text(false);

    let mut out = Vec::new();
    let mut active_id: Option<u64> = None;
    let mut full_start = 0usize;
    let mut inner_start = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.name().as_ref() == note_tag => {
                let mut id_val: Option<i64> = None;
                let mut is_separator = false;
                for attr in e.attributes().flatten() {
                    let val = wordx_span::decode_attr_lossy(&attr);
                    match attr.key.as_ref() {
                        "w:id" => {
                            id_val = val.trim().parse::<i64>().ok();
                        }
                        "w:type" => {
                            is_separator = matches!(
                                val.trim(),
                                "separator" | "continuationSeparator" | "continuationNotice"
                            );
                        }
                        _ => {}
                    }
                }
                if !is_separator && let Some(v) = id_val.filter(|&v| v > 0) {
                    active_id = Some(v as u64);
                    full_start = ev_start;
                    inner_start = ev_end;
                }
            }
            Event::End(ref e) if e.name().as_ref() == note_tag => {
                if let Some(id) = active_id.take() {
                    out.push(ExtractedSourceNote {
                        id,
                        full_span: ByteSpan {
                            start: full_start,
                            end: ev_end,
                        },
                        inner_xml: notes_xml[inner_start..ev_start].to_string(),
                    });
                }
            }
            _ => {}
        }
    }

    Ok(out)
}

fn rewrite_note_inner_xml(
    inner_xml: &str,
    from_kind: NoteKind,
    to_kind: NoteKind,
) -> Result<String, ReviewError> {
    let from_mark = from_kind.mark_tag();
    let to_mark = to_kind.mark_tag();
    let from_ref_style = from_kind.ref_style();
    let to_ref_style = to_kind.ref_style();
    let from_para_style = from_kind.para_style();
    let to_para_style = to_kind.para_style();

    let mut reader = Reader::from_str(inner_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();

    let mut mark_start: Option<usize> = None;
    let mut rstyle_start: Option<usize> = None;
    let mut pstyle_start: Option<usize> = None;
    let mut guard = NoteSkipGuard::default();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Empty(ref e) => {
                if guard.is_skipping() {
                    continue;
                }
                let qn = e.name();
                if qn.as_ref() == from_mark {
                    patches.replace(
                        ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        format!("<{to_mark}/>"),
                    );
                } else if qn.as_ref() == "w:rStyle" && attr_matches(e, "w:val", from_ref_style) {
                    patches.replace(
                        ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        format!(r#"<w:rStyle w:val="{to_ref_style}"/>"#),
                    );
                } else if qn.as_ref() == "w:pStyle" && attr_matches(e, "w:val", from_para_style) {
                    patches.replace(
                        ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        },
                        format!(r#"<w:pStyle w:val="{to_para_style}"/>"#),
                    );
                }
            }
            Event::Start(ref e) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if guard.on_start(tag) {
                    continue;
                }
                if tag == from_mark {
                    mark_start = Some(ev_start);
                } else if tag == "w:rStyle" && attr_matches(e, "w:val", from_ref_style) {
                    rstyle_start = Some(ev_start);
                } else if tag == "w:pStyle" && attr_matches(e, "w:val", from_para_style) {
                    pstyle_start = Some(ev_start);
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if guard.on_end(tag) {
                    continue;
                }
                if tag == from_mark {
                    if let Some(s) = mark_start.take() {
                        patches.replace(
                            ByteSpan {
                                start: s,
                                end: ev_end,
                            },
                            format!("<{to_mark}/>"),
                        );
                    }
                } else if tag == "w:rStyle" {
                    if let Some(s) = rstyle_start.take() {
                        patches.replace(
                            ByteSpan {
                                start: s,
                                end: ev_end,
                            },
                            format!(r#"<w:rStyle w:val="{to_ref_style}"/>"#),
                        );
                    }
                } else if tag == "w:pStyle"
                    && let Some(s) = pstyle_start.take()
                {
                    patches.replace(
                        ByteSpan {
                            start: s,
                            end: ev_end,
                        },
                        format!(r#"<w:pStyle w:val="{to_para_style}"/>"#),
                    );
                }
            }
            _ => {}
        }
    }

    Ok(patches.apply(inner_xml)?)
}

fn rewrite_doc_note_refs(
    doc_xml: &str,
    from_kind: NoteKind,
    to_kind: NoteKind,
    id_map: &HashMap<u64, u64>,
) -> Result<String, ReviewError> {
    struct RefRunState {
        depth: usize,
        rpr_depth: usize,
        rstyle_span: Option<ByteSpan>,
        rstyle_start: Option<usize>,
        converted: bool,
    }

    let from_ref_tag = from_kind.ref_tag();
    let to_ref_tag = to_kind.ref_tag();
    let from_ref_style = from_kind.ref_style();
    let to_ref_style = to_kind.ref_style();

    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();

    let mut depth = 0usize;
    let mut guard = NoteSkipGuard::default();
    let mut run_stack: Vec<RefRunState> = Vec::new();
    let mut pending_ref: Option<(usize, usize, String)> = None;

    let format_ref_tag = |e: &quick_xml::events::BytesStart<'_>, new_id: u64| -> String {
        let mut extra_attrs = String::new();
        for attr in e.attributes().flatten() {
            if attr.key.as_ref() != "w:id" {
                let k = attr.key.as_ref();
                let v = wordx_span::decode_attr_lossy(&attr);
                extra_attrs.push_str(&format!(r#" {k}="{}""#, escape_xml_attr(&v)));
            }
        }
        format!(r#"<{to_ref_tag}{extra_attrs} w:id="{new_id}"/>"#)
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
                if guard.on_start(tag) {
                    continue;
                }
                match tag {
                    "w:r" => {
                        run_stack.push(RefRunState {
                            depth,
                            rpr_depth: 0,
                            rstyle_span: None,
                            rstyle_start: None,
                            converted: false,
                        });
                    }
                    "w:rPr" => {
                        if let Some(top) = run_stack.last_mut()
                            && top.rpr_depth == 0
                            && depth == top.depth + 1
                        {
                            top.rpr_depth = depth;
                        }
                    }
                    "w:rStyle" => {
                        if let Some(top) = run_stack.last_mut()
                            && top.rpr_depth > 0
                            && depth == top.rpr_depth + 1
                            && attr_matches(e, "w:val", from_ref_style)
                        {
                            top.rstyle_start = Some(ev_start);
                        }
                    }
                    t if t == from_ref_tag => {
                        if let Some(old_id) = attr_u64(e, "w:id")
                            && let Some(&new_id) = id_map.get(&old_id)
                        {
                            pending_ref = Some((ev_start, depth, format_ref_tag(e, new_id)));
                            if let Some(top) = run_stack.last_mut()
                                && depth == top.depth + 1
                            {
                                top.converted = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if guard.is_skipping() {
                    continue;
                }
                let child_depth = depth + 1;
                let qn = e.name();
                let tag = qn.as_ref();
                match tag {
                    "w:rStyle" => {
                        if let Some(top) = run_stack.last_mut()
                            && top.rpr_depth > 0
                            && child_depth == top.rpr_depth + 1
                            && attr_matches(e, "w:val", from_ref_style)
                        {
                            top.rstyle_span = Some(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                        }
                    }
                    t if t == from_ref_tag => {
                        if let Some(old_id) = attr_u64(e, "w:id")
                            && let Some(&new_id) = id_map.get(&old_id)
                        {
                            patches.replace(
                                ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                format_ref_tag(e, new_id),
                            );
                            if let Some(top) = run_stack.last_mut()
                                && child_depth == top.depth + 1
                            {
                                top.converted = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::End(ref e) => {
                let closing_depth = depth;
                depth = depth.saturating_sub(1);
                let qn = e.name();
                let tag = qn.as_ref();
                if guard.on_end(tag) {
                    continue;
                }
                match tag {
                    "w:rStyle" => {
                        if let Some(top) = run_stack.last_mut()
                            && top.rpr_depth > 0
                            && closing_depth == top.rpr_depth + 1
                            && let Some(s) = top.rstyle_start.take()
                        {
                            top.rstyle_span = Some(ByteSpan {
                                start: s,
                                end: ev_end,
                            });
                        }
                    }
                    "w:rPr" => {
                        if let Some(top) = run_stack.last_mut()
                            && top.rpr_depth == closing_depth
                        {
                            top.rpr_depth = 0;
                        }
                    }
                    t if t == from_ref_tag => {
                        if let Some((_, ref_d, _)) = pending_ref
                            && ref_d == closing_depth
                            && let Some((s, _, rep)) = pending_ref.take()
                        {
                            patches.replace(
                                ByteSpan {
                                    start: s,
                                    end: ev_end,
                                },
                                rep,
                            );
                        }
                    }
                    "w:r" => {
                        if run_stack
                            .last()
                            .is_some_and(|top| top.depth == closing_depth)
                            && let Some(done) = run_stack.pop()
                            && done.converted
                            && let Some(sp) = done.rstyle_span
                        {
                            patches.replace(sp, format!(r#"<w:rStyle w:val="{to_ref_style}"/>"#));
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Ok(patches.apply(doc_xml)?)
}

/// Migrates one note (`id = Some(n)`) or all user notes (`all = true`) between
/// `word/footnotes.xml` and `word/endnotes.xml`, allocating collision-free positive
/// `w:id` values, converting `<w:footnoteReference>` <-> `<w:endnoteReference>` in
/// `word/document.xml`, swapping `<w:footnoteRef/>` <-> `<w:endnoteRef/>` and note
/// styles while preserving live Zotero/EndNote fields and formatting, and creating
/// destination `word/endnotes.xml` or `word/footnotes.xml` when `dest_notes_xml` is `None`.
pub fn convert_note(
    doc_xml: &str,
    source_notes_xml: &str,
    dest_notes_xml: Option<&str>,
    to_kind: NoteKind,
    id: Option<u64>,
    all: bool,
) -> Result<ConvertNotesResult, ReviewError> {
    if id.is_none() && !all {
        return Err(ReviewError::Edit(
            "specify either a note id (--id) or --all for conversion".to_string(),
        ));
    }
    if id.is_some() && all {
        return Err(ReviewError::Edit(
            "specify either a note id (--id) or --all, not both".to_string(),
        ));
    }

    let from_kind = to_kind.opposite();
    let ref_para_map = extract_note_ref_paragraphs(doc_xml, from_kind)?;
    let source_notes = extract_source_notes_for_convert(source_notes_xml, from_kind)?;

    let selected: Vec<&ExtractedSourceNote> = if let Some(target_id) = id {
        let found = source_notes
            .iter()
            .find(|n| n.id == target_id)
            .ok_or_else(|| {
                ReviewError::Edit(format!(
                    "{:?} w:id='{target_id}' not found in {}",
                    from_kind,
                    from_kind.part_path()
                ))
            })?;
        vec![found]
    } else {
        source_notes.iter().collect()
    };

    if selected.is_empty() {
        return Err(ReviewError::Edit(format!(
            "no user {:?} notes found in {} to convert",
            from_kind,
            from_kind.part_path()
        )));
    }

    let mut next_dest_id = max_note_id_in_doc(doc_xml, to_kind)?;
    if let Some(dest) = dest_notes_xml {
        next_dest_id = next_dest_id.max(max_note_id_in_notes(dest, to_kind)?);
    }
    next_dest_id += 1;

    let mut id_map = HashMap::with_capacity(selected.len());
    let mut mappings = Vec::with_capacity(selected.len());
    let mut src_patches = PatchSet::new();
    let mut dest_fragments = String::new();
    let to_note_tag = to_kind.note_tag();

    for note in selected {
        let new_id = next_dest_id;
        next_dest_id += 1;
        id_map.insert(note.id, new_id);
        mappings.push(ConvertedNoteMapping {
            old_id: note.id,
            new_id,
            para_idx: ref_para_map.get(&note.id).copied(),
        });

        src_patches.delete(note.full_span);
        let rewritten_inner = rewrite_note_inner_xml(&note.inner_xml, from_kind, to_kind)?;
        dest_fragments.push_str(&format!(
            r#"<{to_note_tag} w:id="{new_id}">{rewritten_inner}</{to_note_tag}>"#
        ));
    }

    let updated_source_notes_xml = src_patches.apply(source_notes_xml)?;
    let updated_doc_xml = rewrite_doc_note_refs(doc_xml, from_kind, to_kind, &id_map)?;

    let updated_dest_notes_xml = if let Some(dest_xml) = dest_notes_xml {
        let synced_dest = sync_root_xmlns_and_ignorable(dest_xml, source_notes_xml)?;
        let close_tag = format!("</{}>", to_kind.root_tag());
        let open_prefix = format!("<{}", to_kind.root_tag());
        insert_before_closing_or_expand(
            &synced_dest,
            &close_tag,
            &open_prefix,
            &dest_fragments,
            to_kind.part_path(),
        )?
    } else {
        let root = to_kind.root_tag();
        let note_tag = to_kind.note_tag();
        let shell = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<{root} xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><{note_tag} w:type="separator" w:id="-1"><w:p><w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:separator/></w:r></w:p></{note_tag}><{note_tag} w:type="continuationSeparator" w:id="0"><w:p><w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:continuationSeparator/></w:r></w:p></{note_tag}>{dest_fragments}</{root}>"#
        );
        let created = sync_root_xmlns_and_ignorable(&shell, source_notes_xml)?;
        verify_well_formed_xml(&created)?;
        DocumentIndex::parse(&created)?;
        created
    };

    verify_well_formed_xml(&updated_doc_xml)?;
    verify_well_formed_xml(&updated_source_notes_xml)?;
    verify_well_formed_xml(&updated_dest_notes_xml)?;

    Ok(ConvertNotesResult {
        from_kind,
        to_kind,
        converted: mappings,
        updated_doc_xml,
        updated_source_notes_xml,
        updated_dest_notes_xml,
    })
}

/// Ensures `[Content_Types].xml` idempotently declares `/word/footnotes.xml` or `/word/endnotes.xml`.
pub fn ensure_notes_in_content_types(
    ct_xml: &str,
    kind: NoteKind,
) -> Result<(String, bool), ReviewError> {
    let target_part = format!("/{}", kind.part_path());
    let mut reader = Reader::from_str(ct_xml);
    reader.config_mut().trim_text(false);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == "Override" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "PartName"
                            && wordx_span::decode_attr_lossy(&attr) == target_part
                        {
                            return Ok((ct_xml.to_string(), false));
                        }
                    }
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    let tag = format!(
        r#"<Override PartName="{target_part}" ContentType="{}"/>"#,
        kind.content_type()
    );
    let out =
        insert_before_closing_or_expand(ct_xml, "</Types>", "<Types", &tag, "[Content_Types].xml")?;
    Ok((out, true))
}

/// Ensures `word/_rels/document.xml.rels` idempotently links `footnotes.xml` or `endnotes.xml`.
pub fn ensure_notes_in_rels(rels_xml: &str, kind: NoteKind) -> Result<(String, bool), ReviewError> {
    let target = kind.rel_target();
    let rel_type = kind.rel_type();

    let mut reader = Reader::from_str(rels_xml);
    reader.config_mut().trim_text(false);
    let mut max_id = 0usize;
    let mut exists = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.local_name().as_ref() == "Relationship" {
                    for attr in e.attributes().flatten() {
                        let owned = wordx_span::decode_attr_lossy(&attr);
                        let val = owned.as_str();
                        match attr.key.as_ref() {
                            "Id" => {
                                if let Some(num) =
                                    val.strip_prefix("rId").and_then(|s| s.parse().ok())
                                {
                                    max_id = max_id.max(num);
                                }
                            }
                            "Type" if val == rel_type => exists = true,
                            "Target"
                                if val == target
                                    || val.strip_prefix("/word/") == Some(target)
                                    || val
                                        .rsplit('/')
                                        .next()
                                        .is_some_and(|tail| tail == target) =>
                            {
                                exists = true;
                            }
                            _ => {}
                        }
                    }
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    if exists {
        return Ok((rels_xml.to_string(), false));
    }

    let tag = format!(
        r#"<Relationship Id="rId{}" Type="{rel_type}" Target="{target}"/>"#,
        max_id + 1
    );
    let out = insert_before_closing_or_expand(
        rels_xml,
        "</Relationships>",
        "<Relationships",
        &tag,
        "word/_rels/document.xml.rels",
    )?;
    Ok((out, true))
}

fn build_note_element(id: u64, note_text: &str, kind: NoteKind) -> String {
    let note_tag = kind.note_tag();
    let para_style = kind.para_style();
    let ref_style = kind.ref_style();
    let mark_tag = kind.mark_tag();

    let lines: Vec<&str> = note_text
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    let mut inner = String::new();
    for (idx, line) in lines.iter().enumerate() {
        if idx == 0 {
            let body = format!(" {line}");
            inner.push_str(&format!(
                r#"<w:p><w:pPr><w:pStyle w:val="{para_style}"/></w:pPr><w:r><w:rPr><w:rStyle w:val="{ref_style}"/></w:rPr><{mark_tag}/></w:r><w:r><w:t{}>{}</w:t></w:r></w:p>"#,
                space_preserve_attr(&body),
                escape_xml_text(&body)
            ));
        } else {
            inner.push_str(&format!(
                r#"<w:p><w:pPr><w:pStyle w:val="{para_style}"/></w:pPr><w:r><w:t{}>{}</w:t></w:r></w:p>"#,
                space_preserve_attr(line),
                escape_xml_text(line)
            ));
        }
    }
    format!(r#"<{note_tag} w:id="{id}">{inner}</{note_tag}>"#)
}

fn extract_note_ref_paragraphs(
    doc_xml: &str,
    kind: NoteKind,
) -> Result<HashMap<u64, usize>, ReviewError> {
    let ref_tag = kind.ref_tag();
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);

    let mut map = HashMap::new();
    let mut next_para_idx = 0usize;
    let mut para_stack: Vec<usize> = Vec::new();
    let mut guard = NoteSkipGuard::default();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if tag == "mc:Fallback" {
                    guard.fallback_depth += 1;
                    continue;
                }
                if guard.fallback_depth > 0 {
                    continue;
                }
                if tag == "w:p" {
                    let idx = next_para_idx;
                    next_para_idx += 1;
                    para_stack.push(idx);
                    continue;
                }
                if guard.on_start(tag) {
                    continue;
                }
                if tag == ref_tag
                    && let Some(id) = attr_u64(e, "w:id")
                    && let Some(&p_idx) = para_stack.last()
                {
                    map.entry(id).or_insert(p_idx);
                }
            }
            Ok(Event::Empty(ref e)) => {
                if guard.fallback_depth > 0 {
                    continue;
                }
                let qn = e.name();
                let tag = qn.as_ref();
                if tag == "w:p" {
                    next_para_idx += 1;
                } else if tag == ref_tag
                    && !guard.is_skipping()
                    && let Some(id) = attr_u64(e, "w:id")
                    && let Some(&p_idx) = para_stack.last()
                {
                    map.entry(id).or_insert(p_idx);
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                let tag = qn.as_ref();
                if tag == "mc:Fallback" {
                    guard.fallback_depth = guard.fallback_depth.saturating_sub(1);
                    continue;
                }
                if guard.fallback_depth > 0 {
                    continue;
                }
                if tag == "w:p" {
                    para_stack.pop();
                    continue;
                }
                guard.on_end(tag);
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }
    Ok(map)
}

fn max_note_id_in_doc(doc_xml: &str, kind: NoteKind) -> Result<u64, ReviewError> {
    let ref_tag = kind.ref_tag();
    let mut reader = Reader::from_str(doc_xml);
    let mut max_id = 0u64;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.name().as_ref() == ref_tag
                    && let Some(id) = attr_u64(e, "w:id")
                {
                    max_id = max_id.max(id);
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }
    Ok(max_id)
}

fn max_note_id_in_notes(notes_xml: &str, kind: NoteKind) -> Result<u64, ReviewError> {
    let note_tag = kind.note_tag();
    let mut reader = Reader::from_str(notes_xml);
    let mut max_id = 0u64;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if e.name().as_ref() == note_tag
                    && let Some(id) = attr_u64(e, "w:id")
                {
                    max_id = max_id.max(id);
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }
    Ok(max_id)
}

fn delete_note_body(
    notes_xml: &str,
    id_str: &str,
    kind: NoteKind,
    allow_citation_delete: bool,
) -> Result<(String, bool), ReviewError> {
    let note_tag = kind.note_tag();
    let mut reader = Reader::from_str(notes_xml);
    reader.config_mut().trim_text(false);
    let mut matched_spans = Vec::new();
    let mut target_start: Option<usize> = None;

    let is_separator_note = |e: &quick_xml::events::BytesStart<'_>| -> bool {
        e.attributes().flatten().any(|a| {
            let val = wordx_span::decode_attr_lossy(&a);
            match a.key.as_ref() {
                "w:type" => matches!(
                    val.trim(),
                    "separator" | "continuationSeparator" | "continuationNotice"
                ),
                "w:id" => val.trim().parse::<i64>().is_ok_and(|v| v <= 0),
                _ => false,
            }
        })
    };

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.name().as_ref() == note_tag => {
                if attr_matches(e, "w:id", id_str) {
                    if is_separator_note(e) {
                        return Err(ReviewError::Edit(format!(
                            "refusing to delete {:?} separator note (w:id='{id_str}')",
                            kind
                        )));
                    }
                    target_start = Some(ev_start);
                }
            }
            Event::Empty(ref e) if e.name().as_ref() == note_tag => {
                if attr_matches(e, "w:id", id_str) {
                    if is_separator_note(e) {
                        return Err(ReviewError::Edit(format!(
                            "refusing to delete {:?} separator note (w:id='{id_str}')",
                            kind
                        )));
                    }
                    matched_spans.push(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                }
            }
            Event::End(ref e) if e.name().as_ref() == note_tag => {
                if let Some(start) = target_start.take() {
                    matched_spans.push(ByteSpan { start, end: ev_end });
                }
            }
            _ => {}
        }
    }

    if matched_spans.is_empty() {
        return Ok((notes_xml.to_string(), false));
    }

    if !allow_citation_delete {
        let notes_idx = DocumentIndex::parse(notes_xml)?;
        let cites = wordx_cite::detect_citations(notes_xml, &notes_idx);
        let has_cite = cites.iter().any(|c| {
            matched_spans
                .iter()
                .any(|sp| c.span.start >= sp.start && c.span.end <= sp.end)
        });
        if has_cite {
            return Err(ReviewError::Edit(format!(
                "refusing to delete {:?} w:id='{id_str}' because it contains managed citation fields (pass --allow-citation-delete to override)",
                kind
            )));
        }
    }

    let mut patches = PatchSet::new();
    for sp in matched_spans {
        patches.delete(sp);
    }
    Ok((patches.apply(notes_xml)?, true))
}

fn is_other_run_content(name: &str) -> bool {
    matches!(
        name,
        "w:t"
            | "w:delText"
            | "w:fldChar"
            | "w:instrText"
            | "w:delInstrText"
            | "w:noBreakHyphen"
            | "w:softHyphen"
            | "w:drawing"
            | "w:pict"
            | "w:object"
            | "w:ruby"
            | "w:sym"
            | "w:tab"
            | "w:br"
            | "w:cr"
            | "w:ptab"
            | "w:pgNum"
            | "w:separator"
            | "w:continuationSeparator"
            | "w:footnoteRef"
            | "w:endnoteRef"
            | "w:annotationRef"
            | "w:commentReference"
            | "w:footnoteReference"
            | "w:endnoteReference"
            | "w:dayShort"
            | "w:monthShort"
            | "w:yearShort"
            | "w:dayLong"
            | "w:monthLong"
            | "w:yearLong"
            | "w:lastRenderedPageBreak"
            | "m:oMath"
            | "m:oMathPara"
            | "mc:AlternateContent"
    )
}

fn delete_note_refs_in_doc(
    doc_xml: &str,
    id_str: &str,
    kind: NoteKind,
) -> Result<(String, bool), ReviewError> {
    struct DelRefRunState {
        depth: usize,
        start: usize,
        has_target_ref: bool,
        has_other_content: bool,
        target_ref_spans: Vec<ByteSpan>,
    }

    let ref_tag = kind.ref_tag();
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();

    let mut depth = 0usize;
    let mut guard = NoteSkipGuard::default();
    let mut run_stack: Vec<DelRefRunState> = Vec::new();
    let mut pending_target_ref: Option<(usize, usize, bool)> = None;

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
                if guard.on_start(tag) {
                    continue;
                }
                match tag {
                    "w:r" => {
                        if let Some(outer) = run_stack.last_mut()
                            && depth == outer.depth + 1
                        {
                            outer.has_other_content = true;
                        }
                        run_stack.push(DelRefRunState {
                            depth,
                            start: ev_start,
                            has_target_ref: false,
                            has_other_content: false,
                            target_ref_spans: Vec::new(),
                        });
                    }
                    t if t == ref_tag => {
                        let in_direct_run =
                            run_stack.last().is_some_and(|top| depth == top.depth + 1);
                        if attr_matches(e, "w:id", id_str) {
                            if in_direct_run && let Some(top) = run_stack.last_mut() {
                                top.has_target_ref = true;
                            }
                            pending_target_ref = Some((ev_start, depth, in_direct_run));
                        } else if in_direct_run && let Some(top) = run_stack.last_mut() {
                            top.has_other_content = true;
                        }
                    }
                    name if run_stack.last().is_some_and(|top| depth == top.depth + 1)
                        && is_other_run_content(name) =>
                    {
                        if let Some(top) = run_stack.last_mut() {
                            top.has_other_content = true;
                        }
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if guard.is_skipping() {
                    continue;
                }
                let child_depth = depth + 1;
                let qn = e.name();
                let tag = qn.as_ref();
                match tag {
                    t if t == ref_tag => {
                        let in_direct_run = run_stack
                            .last()
                            .is_some_and(|top| child_depth == top.depth + 1);
                        if attr_matches(e, "w:id", id_str) {
                            let span = ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            };
                            if in_direct_run && let Some(top) = run_stack.last_mut() {
                                top.has_target_ref = true;
                                top.target_ref_spans.push(span);
                            } else {
                                patches.delete(span);
                            }
                        } else if in_direct_run && let Some(top) = run_stack.last_mut() {
                            top.has_other_content = true;
                        }
                    }
                    name if run_stack
                        .last()
                        .is_some_and(|top| child_depth == top.depth + 1)
                        && is_other_run_content(name) =>
                    {
                        if let Some(top) = run_stack.last_mut() {
                            top.has_other_content = true;
                        }
                    }
                    _ => {}
                }
            }
            Event::End(ref e) => {
                let closing_depth = depth;
                depth = depth.saturating_sub(1);
                let qn = e.name();
                let tag = qn.as_ref();
                if guard.on_end(tag) {
                    continue;
                }
                match tag {
                    t if t == ref_tag => {
                        if let Some((start, ref_d, was_in_run)) = pending_target_ref
                            && ref_d == closing_depth
                        {
                            pending_target_ref = None;
                            let span = ByteSpan { start, end: ev_end };
                            if was_in_run
                                && let Some(top) = run_stack.last_mut()
                                && closing_depth == top.depth + 1
                            {
                                top.target_ref_spans.push(span);
                            } else {
                                patches.delete(span);
                            }
                        }
                    }
                    "w:r" => {
                        if run_stack
                            .last()
                            .is_some_and(|top| top.depth == closing_depth)
                            && let Some(done) = run_stack.pop()
                            && done.has_target_ref
                        {
                            if !done.has_other_content {
                                patches.delete(ByteSpan {
                                    start: done.start,
                                    end: ev_end,
                                });
                            } else {
                                for sp in done.target_ref_spans {
                                    patches.delete(sp);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        return Ok((doc_xml.to_string(), false));
    }
    Ok((patches.apply(doc_xml)?, true))
}

fn attr_u64(e: &quick_xml::events::BytesStart<'_>, key: &str) -> Option<u64> {
    wordx_span::attr_value_lossy(e, key).and_then(|v| {
        v.trim()
            .parse::<i64>()
            .ok()
            .filter(|&n| n > 0)
            .map(|n| n as u64)
    })
}

fn attr_matches(e: &quick_xml::events::BytesStart<'_>, key: &str, expected: &str) -> bool {
    wordx_span::attr_value_lossy(e, key).is_some_and(|v| v == expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_lists_and_deletes_footnotes_from_scratch_and_endnotes() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>The adaptive solver converges rapidly in Ensemble A.</w:t></w:r></w:p></w:body></w:document>"#;

        let res1 = add_note(
            doc,
            None,
            &ParaSelector::Index(0),
            Some("adaptive solver"),
            "Defined via residual norm tolerance.",
            NoteKind::Footnote,
        )
        .unwrap();

        assert_eq!(res1.id, 1);
        assert_eq!(res1.para_idx, 0);
        verify_well_formed_xml(&res1.updated_doc_xml).unwrap();
        verify_well_formed_xml(&res1.updated_notes_xml).unwrap();
        assert!(res1.updated_doc_xml.contains(
            r#"<w:rStyle w:val="FootnoteReference"/></w:rPr><w:footnoteReference w:id="1"/>"#
        ));
        assert!(
            res1.updated_notes_xml
                .contains(r#"w:type="separator" w:id="-1""#)
        );
        assert!(
            res1.updated_notes_xml
                .contains(r#"w:type="continuationSeparator" w:id="0""#)
        );

        let idx1 = DocumentIndex::parse(&res1.updated_doc_xml).unwrap();
        assert_eq!(
            idx1.paragraphs[0].final_text,
            "The adaptive solver converges rapidly in Ensemble A."
        );

        let res2 = add_note(
            &res1.updated_doc_xml,
            Some(&res1.updated_notes_xml),
            &ParaSelector::Index(0),
            None,
            "See Methods for details.",
            NoteKind::Footnote,
        )
        .unwrap();
        assert_eq!(res2.id, 2);

        let listed = list_notes(
            &res2.updated_notes_xml,
            &res2.updated_doc_xml,
            NoteKind::Footnote,
        )
        .unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, 1);
        assert_eq!(listed[0].text, "Defined via residual norm tolerance.");
        assert_eq!(listed[0].para_idx, Some(0));
        assert_eq!(listed[1].id, 2);
        assert_eq!(listed[1].text, "See Methods for details.");

        let (del_doc, del_notes) = delete_note(
            &res2.updated_doc_xml,
            &res2.updated_notes_xml,
            1,
            NoteKind::Footnote,
        )
        .unwrap();
        let after_del = list_notes(&del_notes, &del_doc, NoteKind::Footnote).unwrap();
        assert_eq!(after_del.len(), 1);
        assert_eq!(after_del[0].id, 2);
        assert!(!del_doc.contains(r#"w:footnoteReference w:id="1""#));

        // Endnote check
        let end_res = add_note(
            doc,
            None,
            &ParaSelector::Index(0),
            Some("Ensemble A"),
            "Synthetic Benchmark Ensemble A.",
            NoteKind::Endnote,
        )
        .unwrap();
        assert_eq!(end_res.id, 1);
        assert!(end_res.updated_doc_xml.contains(
            r#"<w:rStyle w:val="EndnoteReference"/></w:rPr><w:endnoteReference w:id="1"/>"#
        ));
        assert!(end_res.updated_notes_xml.contains("<w:endnotes"));
        let end_listed = list_notes(
            &end_res.updated_notes_xml,
            &end_res.updated_doc_xml,
            NoteKind::Endnote,
        )
        .unwrap();
        assert_eq!(end_listed.len(), 1);
        assert_eq!(end_listed[0].kind, NoteKind::Endnote);
    }

    #[test]
    fn registers_notes_in_content_types_and_rels_idempotently() {
        let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
        let (ct1, c1) = ensure_notes_in_content_types(ct, NoteKind::Footnote).unwrap();
        assert!(c1);
        assert!(ct1.contains("/word/footnotes.xml"));
        let (ct2, c2) = ensure_notes_in_content_types(&ct1, NoteKind::Footnote).unwrap();
        assert!(!c2);
        assert_eq!(ct1, ct2);
        let (ct3, c3) = ensure_notes_in_content_types(&ct2, NoteKind::Endnote).unwrap();
        assert!(c3);
        assert!(ct3.contains("/word/endnotes.xml"));

        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;
        let (r1, rc1) = ensure_notes_in_rels(rels, NoteKind::Footnote).unwrap();
        assert!(rc1);
        assert!(r1.contains(r#"Id="rId2""#));
        assert!(r1.contains(r#"Target="footnotes.xml""#));
        let (r2, rc2) = ensure_notes_in_rels(&r1, NoteKind::Footnote).unwrap();
        assert!(!rc2);
        assert_eq!(r1, r2);
    }

    #[test]
    fn delete_note_guards_citations_unless_allowed() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Claim</w:t></w:r><w:r><w:rPr><w:rStyle w:val="FootnoteReference"/></w:rPr><w:footnoteReference w:id="1"/></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let notes = concat!(
            r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:footnote w:id="1"><w:p><w:r><w:footnoteRef/></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"fn1","citationItems":[]} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(Smith, 2020)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"</w:p></w:footnote></w:footnotes>"#
        );

        let err = delete_note(doc, notes, 1, NoteKind::Footnote).unwrap_err();
        assert!(err.to_string().contains("managed citation fields"));

        let (doc2, notes2) =
            delete_note_with_opts(doc, notes, 1, NoteKind::Footnote, true).unwrap();
        assert!(!doc2.contains(r#"w:id="1""#));
        assert!(!notes2.contains(r#"w:id="1""#));
    }

    #[test]
    fn converts_footnotes_to_endnotes_and_back_preserving_citations_and_collision_free_ids() {
        let base_doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p><w:r><w:t>Claim one</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Claim two</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );

        let fn1 = add_note(
            base_doc,
            None,
            &ParaSelector::Index(0),
            None,
            "First footnote note.",
            NoteKind::Footnote,
        )
        .unwrap();
        let fn2 = add_note(
            &fn1.updated_doc_xml,
            Some(&fn1.updated_notes_xml),
            &ParaSelector::Index(1),
            None,
            "Second footnote note.",
            NoteKind::Footnote,
        )
        .unwrap();

        // Inject a live Zotero citation field inside footnote #2 body and an existing endnote #1.
        let footnotes_with_cite = fn2.updated_notes_xml.replace(
            " Second footnote note.",
            r#" Second footnote note.</w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"fn2","citationItems":[]} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(Smith, 2024)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t>"#,
        );
        let existing_en = add_note(
            &fn2.updated_doc_xml,
            None,
            &ParaSelector::Index(0),
            Some("Claim one"),
            "Pre-existing endnote.",
            NoteKind::Endnote,
        )
        .unwrap();

        // Convert single footnote #2 -> endnote (must allocate collision-free w:id="2" since endnote #1 exists).
        let conv_single = convert_note(
            &existing_en.updated_doc_xml,
            &footnotes_with_cite,
            Some(&existing_en.updated_notes_xml),
            NoteKind::Endnote,
            Some(2),
            false,
        )
        .unwrap();
        assert_eq!(conv_single.converted.len(), 1);
        assert_eq!(conv_single.converted[0].old_id, 2);
        assert_eq!(conv_single.converted[0].new_id, 2);
        assert_eq!(conv_single.converted[0].para_idx, Some(1));
        assert!(
            !conv_single
                .updated_doc_xml
                .contains(r#"<w:footnoteReference w:id="2"/>"#)
        );
        assert!(conv_single.updated_doc_xml.contains(
            r#"<w:rStyle w:val="EndnoteReference"/></w:rPr><w:endnoteReference w:id="2"/>"#
        ));
        assert!(
            conv_single
                .updated_dest_notes_xml
                .contains("<w:endnoteRef/>")
        );
        assert!(
            conv_single
                .updated_dest_notes_xml
                .contains(r#"<w:pStyle w:val="EndnoteText"/>"#)
        );
        assert!(
            conv_single
                .updated_dest_notes_xml
                .contains("ADDIN ZOTERO_ITEM CSL_CITATION")
        );
        assert!(!conv_single.updated_source_notes_xml.contains(r#"w:id="2""#));

        // Now convert all remaining footnotes (#1) -> endnotes (allocates w:id="3").
        let conv_all = convert_note(
            &conv_single.updated_doc_xml,
            &conv_single.updated_source_notes_xml,
            Some(&conv_single.updated_dest_notes_xml),
            NoteKind::Endnote,
            None,
            true,
        )
        .unwrap();
        assert_eq!(conv_all.converted.len(), 1);
        assert_eq!(conv_all.converted[0].old_id, 1);
        assert_eq!(conv_all.converted[0].new_id, 3);
        let remaining_fn = list_notes(
            &conv_all.updated_source_notes_xml,
            &conv_all.updated_doc_xml,
            NoteKind::Footnote,
        )
        .unwrap();
        assert!(remaining_fn.is_empty());
        let all_en = list_notes(
            &conv_all.updated_dest_notes_xml,
            &conv_all.updated_doc_xml,
            NoteKind::Endnote,
        )
        .unwrap();
        assert_eq!(all_en.len(), 3);

        // Roundtrip endnote #2 back to footnote (allocates w:id="1" because footnotes had 0 user notes left).
        let conv_back = convert_note(
            &conv_all.updated_doc_xml,
            &conv_all.updated_dest_notes_xml,
            Some(&conv_all.updated_source_notes_xml),
            NoteKind::Footnote,
            Some(2),
            false,
        )
        .unwrap();
        assert_eq!(conv_back.converted[0].new_id, 1);
        assert!(
            conv_back
                .updated_doc_xml
                .contains(r#"<w:footnoteReference w:id="1"/>"#)
        );
        assert!(
            conv_back
                .updated_dest_notes_xml
                .contains("ADDIN ZOTERO_ITEM CSL_CITATION")
        );
    }

    #[test]
    fn crlf_multiline_note_strips_carriage_returns_from_wt() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Claim</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let res = add_note(
            doc,
            None,
            &ParaSelector::Index(0),
            None,
            "First line\r\nSecond line\r",
            NoteKind::Footnote,
        )
        .unwrap();
        assert!(!res.updated_notes_xml.contains('\r'));
        assert!(res.updated_notes_xml.contains(" First line</w:t>"));
        assert!(res.updated_notes_xml.contains("<w:t>Second line</w:t>"));
    }

    #[test]
    fn delete_note_removes_paired_reference_elements_cleanly() {
        let doc = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Keep me</w:t><w:footnoteReference w:id="1"></w:footnoteReference></w:r>"#,
            r#"<w:r><w:rPr><w:rStyle w:val="FootnoteReference"></w:rStyle></w:rPr><w:footnoteReference w:id="2"></w:footnoteReference></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Endnote</w:t><w:endnoteReference w:id="1"></w:endnoteReference></w:r></w:p>"#,
            r#"</w:body></w:document>"#
        );
        let footnotes = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:footnote w:id="1"><w:p><w:r><w:t>One</w:t></w:r></w:p></w:footnote>"#,
            r#"<w:footnote w:id="2"><w:p><w:r><w:t>Two</w:t></w:r></w:p></w:footnote>"#,
            r#"</w:footnotes>"#
        );
        let endnotes = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:endnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:endnote w:id="1"><w:p><w:r><w:t>End One</w:t></w:r></w:p></w:endnote>"#,
            r#"</w:endnotes>"#
        );

        let (doc1, fn1) = delete_note(doc, footnotes, 1, NoteKind::Footnote).unwrap();
        verify_well_formed_xml(&doc1).unwrap();
        verify_well_formed_xml(&fn1).unwrap();
        assert_eq!(doc1.matches("</w:footnoteReference>").count(), 1);
        assert!(!doc1.contains(r#"<w:footnoteReference w:id="1""#));
        assert!(doc1.contains("<w:t>Keep me</w:t>"));
        assert!(doc1.contains(r#"<w:footnoteReference w:id="2"></w:footnoteReference>"#));
        assert!(doc1.contains(r#"<w:endnoteReference w:id="1"></w:endnoteReference>"#));

        let (doc2, fn2) = delete_note(&doc1, &fn1, 2, NoteKind::Footnote).unwrap();
        verify_well_formed_xml(&doc2).unwrap();
        verify_well_formed_xml(&fn2).unwrap();
        assert!(!doc2.contains("w:footnoteReference"));
        assert!(!doc2.contains("</w:footnoteReference>"));

        let (doc3, en1) = delete_note(&doc2, endnotes, 1, NoteKind::Endnote).unwrap();
        verify_well_formed_xml(&doc3).unwrap();
        verify_well_formed_xml(&en1).unwrap();
        assert!(!doc3.contains("w:endnoteReference"));
        assert!(!doc3.contains("</w:endnoteReference>"));
        assert!(doc3.contains("<w:t>Endnote</w:t>"));
    }
}
