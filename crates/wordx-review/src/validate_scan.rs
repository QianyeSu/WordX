use std::collections::{BTreeSet, HashSet};

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use wordx_span::XmlWellFormedChecker;

use crate::bookmarks::BookmarkIssue;

/// A `<w:hyperlink>` element captured during a single-pass [`PartValidationScan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedHyperlink {
    /// Zero-based index of the hyperlink in document order.
    pub index: usize,
    /// Optional `r:id` attribute value.
    pub r_id: Option<String>,
    /// Optional `w:anchor` attribute value.
    pub anchor: Option<String>,
    /// Visible display text collected inside non-deleted `<w:t>` runs of the hyperlink.
    pub text: String,
    /// Zero-based paragraph index containing this hyperlink, if any.
    pub para_idx: Option<usize>,
}

/// An external-image relationship reference on `<a:blip>` or `<v:imagedata>` captured during
/// [`PartValidationScan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedImageRelRef {
    /// Qualified element name (e.g. `a:blip` or `v:imagedata`).
    pub elem_qname: String,
    /// Attribute key (one of `r:link`, `r:embed`, `r:id`, `o:relid`).
    pub attr_key: String,
    /// Trimmed non-empty relationship ID value.
    pub rel_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum InvariantFact {
    Error(String),
    RelRef(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RevTextScope {
    Del,
    Ins,
}

struct TcCheckState {
    tbl_depth: usize,
    has_p: bool,
    last_block_is_tbl: bool,
}

#[derive(Default)]
struct InvariantScope {
    rev_stack: Vec<RevTextScope>,
    fld_depth: usize,
    tc_stack: Vec<TcCheckState>,
}

struct ActiveLink {
    index: usize,
    r_id: Option<String>,
    anchor: Option<String>,
    para_idx: Option<usize>,
    text: String,
    nested_hyperlink_depth: usize,
    del_depth: usize,
    txbx_depth: usize,
}

/// Result of a single streaming `quick_xml::Reader` pass over one OOXML XML part.
///
/// Captures XML well-formedness / lexical namespace errors, root `mc:Ignorable` mismatches,
/// document structural invariants, hyperlinks, bookmarks, Windows refusal triggers,
/// `<wp:docPr>` IDs, relationship ID references, and security audit triggers in one scan.
#[derive(Debug, Clone)]
pub struct PartValidationScan {
    /// Normalized archive path of the scanned part.
    pub normalized_part: String,
    /// First XML well-formedness or lexical namespace-scope error, matching
    /// `wordx_span::verify_well_formed_part_xml`.
    pub well_formed_error: Option<String>,
    /// Underlying `quick_xml` lexer/parser error if scanning aborted before `Event::Eof`.
    pub quick_xml_error: Option<String>,
    /// Prefixes listed in the root element's `mc:Ignorable` that lack a matching `xmlns:*` binding.
    pub missing_root_ignorable: Vec<String>,
    /// Hyperlinks collected outside `<mc:Fallback>`, matching `list_hyperlinks`.
    pub hyperlinks: Vec<ScannedHyperlink>,
    /// Bookmark structural issues collected outside `<mc:Fallback>`.
    pub bookmark_issues: Vec<BookmarkIssue>,
    /// Whether `<w:footnotePr>` was encountered outside `<mc:Fallback>`.
    pub has_footnote_pr: bool,
    /// Whether `<w:endnotePr>` was encountered outside `<mc:Fallback>`.
    pub has_endnote_pr: bool,
    /// Nested `<w:sdt>` inside `<w:sdtContent>` hits outside `<mc:Fallback>`.
    pub nested_sdts: Vec<(Option<usize>, String)>,
    /// Count of `<w:numPicBullet>` elements outside `<mc:Fallback>`.
    pub num_pic_bullet_count: usize,
    /// `<wp:docPr id="..."/>` identifiers outside `<mc:Fallback>`, in document order.
    pub docpr_ids: Vec<String>,
    /// All `r:*` and `o:relid` relationship IDs across the entire part (including `<mc:Fallback>`).
    pub all_rel_ids: BTreeSet<String>,
    /// Macro/ActiveX `ContentType` attribute values (populated when scanning `[Content_Types].xml`).
    pub macro_content_types: Vec<String>,
    /// `r:id` values from `<w:attachedTemplate>` (populated when scanning `word/settings.xml`).
    pub attached_template_rids: Vec<Option<String>>,
    /// Image relationship references from `<a:blip>` / `<v:imagedata>` (for security auditing).
    pub image_rel_refs: Vec<ScannedImageRelRef>,
    invariant_facts: Vec<InvariantFact>,
}

fn decode_attr(attr: &quick_xml::events::attributes::Attribute<'_>) -> String {
    wordx_span::decode_attr_value(attr)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_else(|_| attr.value.to_string())
}

fn normalize_part_path(part_name: &str) -> String {
    part_name
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_string()
}

fn check_fld_char(
    part_name: &str,
    e: &BytesStart<'_>,
    scope: &mut InvariantScope,
    facts: &mut Vec<InvariantFact>,
) {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == "w:fldCharType" || attr.key.local_name().as_ref() == "fldCharType" {
            let val = decode_attr(&attr);
            match val.as_str() {
                "begin" => scope.fld_depth += 1,
                "separate" if scope.fld_depth == 0 => facts.push(InvariantFact::Error(format!(
                    "[FLD-UNBALANCED] {part_name}: <w:fldChar w:fldCharType=\"separate\"/> without matching begin"
                ))),
                "end" => {
                    if scope.fld_depth == 0 {
                        facts.push(InvariantFact::Error(format!(
                            "[FLD-UNBALANCED] {part_name}: <w:fldChar w:fldCharType=\"end\"/> without matching begin"
                        )));
                    } else {
                        scope.fld_depth -= 1;
                    }
                }
                _ => {}
            }
            break;
        }
    }
}

fn check_root_ignorable(e: &BytesStart<'_>) -> Vec<String> {
    let mut namespaces: Vec<String> = Vec::new();
    let mut mc_ignorable: Vec<String> = Vec::new();
    for attr in e.attributes().flatten() {
        let k = attr.key.as_ref();
        if let Some(prefix) = k.strip_prefix("xmlns:") {
            namespaces.push(prefix.to_string());
        } else if k == "mc:Ignorable" {
            mc_ignorable = decode_attr(&attr)
                .split_whitespace()
                .map(str::to_string)
                .collect();
        }
    }
    mc_ignorable
        .into_iter()
        .filter(|p| !namespaces.iter().any(|ns| ns == p))
        .collect()
}

fn collect_all_rel_ids_and_security(
    e: &BytesStart<'_>,
    norm: &str,
    all_rel_ids: &mut BTreeSet<String>,
    macro_content_types: &mut Vec<String>,
    attached_template_rids: &mut Vec<Option<String>>,
    image_rel_refs: &mut Vec<ScannedImageRelRef>,
) {
    let is_ct = norm == "[Content_Types].xml";
    let lname_bytes = e.local_name();
    let lname = lname_bytes.as_ref();
    let is_attached_tpl = norm == "word/settings.xml" && lname == "attachedTemplate";
    let is_img_elem = !is_ct && matches!(lname, "blip" | "imagedata");

    let mut attached_rid: Option<String> = None;
    let mut elem_qname_cached: Option<String> = None;

    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        let is_rel_attr = key.starts_with("r:") || key == "o:relid";

        if is_rel_attr {
            let decoded = decode_attr(&attr);
            let trimmed = decoded.trim();
            if !trimmed.is_empty() {
                all_rel_ids.insert(trimmed.to_string());
            }
            if is_attached_tpl && key == "r:id" && attached_rid.is_none() {
                attached_rid = Some(trimmed.to_string());
            } else if is_img_elem
                && matches!(key, "r:link" | "r:embed" | "r:id" | "o:relid")
                && !trimmed.is_empty()
            {
                let qn = elem_qname_cached
                    .get_or_insert_with(|| e.name().as_ref().to_string())
                    .clone();
                image_rel_refs.push(ScannedImageRelRef {
                    elem_qname: qn,
                    attr_key: key.to_string(),
                    rel_id: trimmed.to_string(),
                });
            }
        } else if is_ct && key == "ContentType" {
            let ct = decode_attr(&attr);
            let lower = ct.to_ascii_lowercase();
            if lower.contains("vbaproject")
                || lower.contains("activex")
                || lower.contains("macroenabled")
            {
                macro_content_types.push(ct);
            }
        }
    }

    if is_attached_tpl {
        attached_template_rids.push(attached_rid);
    }
}

fn check_element_invariant_attrs(
    part_name: &str,
    e: &BytesStart<'_>,
    seen_rev_ids: &mut HashSet<String>,
    facts: &mut Vec<InvariantFact>,
) {
    let qn = e.name();
    let is_rev = qn.as_ref() == "w:ins" || qn.as_ref() == "w:del";

    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        let is_para_id = key == "w14:paraId" || attr.key.local_name().as_ref() == "paraId";
        let is_rev_id = is_rev && key == "w:id";
        let is_rel_ref = matches!(key, "r:id" | "r:embed" | "r:link");
        if !is_para_id && !is_rev_id && !is_rel_ref {
            continue;
        }
        let val = decode_attr(&attr);

        if is_para_id {
            match u32::from_str_radix(val.trim(), 16) {
                Ok(n) if n > 0 && n < 0x8000_0000 => {}
                Ok(_) => facts.push(InvariantFact::Error(format!(
                    "{part_name}: invalid w14:paraId='{val}' (must be in 00000001..7FFFFFFF)"
                ))),
                Err(_) => facts.push(InvariantFact::Error(format!(
                    "{part_name}: non-hex w14:paraId='{val}'"
                ))),
            }
        }

        if is_rev_id && !seen_rev_ids.insert(val.clone()) {
            facts.push(InvariantFact::Error(format!(
                "{part_name}: duplicate revision w:id='{val}'"
            )));
        }

        if is_rel_ref {
            facts.push(InvariantFact::RelRef(val));
        }
    }
}

fn extract_hyperlink_attrs(e: &BytesStart<'_>) -> (Option<String>, Option<String>) {
    let mut r_id = None;
    let mut anchor = None;
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        if key == "r:id" {
            r_id = Some(decode_attr(&attr));
        } else if key == "w:anchor" {
            anchor = Some(decode_attr(&attr));
        }
    }
    (r_id, anchor)
}

fn handle_bookmark_start(
    e: &BytesStart<'_>,
    cur_p: Option<usize>,
    seen_start_ids: &mut HashSet<String>,
    open_starts: &mut Vec<(String, Option<String>, Option<usize>)>,
    issues: &mut Vec<BookmarkIssue>,
) {
    let mut id = None;
    let mut name = None;
    for attr in e.attributes().flatten() {
        match attr.key.as_ref() {
            "w:id" => id = Some(decode_attr(&attr)),
            "w:name" => name = Some(decode_attr(&attr)),
            _ => {}
        }
    }
    let Some(id) = id else {
        return;
    };
    if !seen_start_ids.insert(id.clone()) {
        issues.push(BookmarkIssue {
            kind: "duplicate_id".to_string(),
            id: id.clone(),
            name: name.clone(),
            para_idx: cur_p,
            message: format!("duplicate <w:bookmarkStart w:id='{id}'/>"),
        });
    }
    open_starts.push((id, name, cur_p));
}

fn handle_bookmark_end(
    e: &BytesStart<'_>,
    cur_p: Option<usize>,
    open_starts: &mut Vec<(String, Option<String>, Option<usize>)>,
    issues: &mut Vec<BookmarkIssue>,
) {
    let mut id = None;
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == "w:id" {
            id = Some(decode_attr(&attr));
            break;
        }
    }
    let Some(id) = id else {
        return;
    };
    if let Some(pos) = open_starts.iter().rposition(|(sid, _, _)| *sid == id) {
        open_starts.remove(pos);
    } else {
        issues.push(BookmarkIssue {
            kind: "unpaired_end".to_string(),
            id: id.clone(),
            name: None,
            para_idx: cur_p,
            message: format!(
                "unpaired <w:bookmarkEnd w:id='{id}'/> without matching <w:bookmarkStart>"
            ),
        });
    }
}

fn collect_docpr_ids(e: &BytesStart<'_>, docpr_ids: &mut Vec<String>) {
    if e.local_name().as_ref() == "docPr" {
        for attr in e.attributes().flatten() {
            if attr.key.local_name().as_ref() == "id" {
                let id = decode_attr(&attr).trim().to_string();
                if !id.is_empty() {
                    docpr_ids.push(id);
                }
            }
        }
    }
}

impl PartValidationScan {
    /// Scans an OOXML XML part in a single `quick_xml::Reader` pass and collects all validation
    /// facts needed by `wordx validate` and related workflows.
    pub fn scan(part_name: &str, xml: &str) -> Self {
        let norm = normalize_part_path(part_name);
        let mut reader = Reader::from_str(xml);
        reader.config_mut().trim_text(false);

        let mut wf_checker = XmlWellFormedChecker::new();
        let mut well_formed_error: Option<String> = None;
        let mut quick_xml_error: Option<String> = None;
        let mut saw_first_elem = false;
        let mut missing_root_ignorable: Vec<String> = Vec::new();

        // Shared <mc:Fallback> and paragraph tracking
        let mut fallback_depth = 0usize;
        let mut next_para_idx = 0usize;
        let mut para_stack: Vec<usize> = Vec::new();

        // Document invariants state
        let mut seen_rev_ids: HashSet<String> = HashSet::new();
        let mut scopes = vec![InvariantScope::default()];
        let mut invariant_facts: Vec<InvariantFact> = Vec::new();

        // Hyperlink state
        let mut hyperlinks: Vec<ScannedHyperlink> = Vec::new();
        let mut outer_del_depth = 0usize;
        let mut in_hyperlink_t = false;
        let mut active_link: Option<ActiveLink> = None;

        // Bookmark state
        let mut bookmark_issues: Vec<BookmarkIssue> = Vec::new();
        let mut seen_bm_start_ids: HashSet<String> = HashSet::new();
        let mut open_bm_starts: Vec<(String, Option<String>, Option<usize>)> = Vec::new();

        // Windows refusal lint state
        let mut has_footnote_pr = false;
        let mut has_endnote_pr = false;
        let mut sdt_content_depth = 0usize;
        let mut nested_sdts: Vec<(Option<usize>, String)> = Vec::new();
        let mut num_pic_bullet_count = 0usize;

        // docPr / media / security state
        let mut docpr_ids: Vec<String> = Vec::new();
        let mut all_rel_ids: BTreeSet<String> = BTreeSet::new();
        let mut macro_content_types: Vec<String> = Vec::new();
        let mut attached_template_rids: Vec<Option<String>> = Vec::new();
        let mut image_rel_refs: Vec<ScannedImageRelRef> = Vec::new();

        loop {
            let pos = reader.buffer_position() as usize;
            let event = match reader.read_event() {
                Ok(ev) => ev,
                Err(e) => {
                    let msg = e.to_string();
                    quick_xml_error = Some(msg.clone());
                    if well_formed_error.is_none() {
                        well_formed_error = Some(
                            wordx_span::SpanError::XmlParse {
                                offset: pos,
                                detail: msg,
                            }
                            .to_string(),
                        );
                    }
                    break;
                }
            };

            if matches!(event, Event::Eof) {
                if well_formed_error.is_none()
                    && let Err(err) = wf_checker.finish(pos)
                {
                    well_formed_error = Some(err.to_string());
                }
                break;
            }

            if well_formed_error.is_none()
                && let Err(err) = wf_checker.check_event(xml, pos, &event)
            {
                well_formed_error = Some(err.to_string());
            }

            match event {
                Event::Start(ref e) => {
                    if !saw_first_elem {
                        saw_first_elem = true;
                        missing_root_ignorable = check_root_ignorable(e);
                    }

                    // Media rel IDs and security triggers are scanned even inside <mc:Fallback>.
                    collect_all_rel_ids_and_security(
                        e,
                        &norm,
                        &mut all_rel_ids,
                        &mut macro_content_types,
                        &mut attached_template_rids,
                        &mut image_rel_refs,
                    );

                    let qn = e.name();
                    let qname = qn.as_ref();
                    if qname == "mc:Fallback" {
                        fallback_depth += 1;
                        continue;
                    }
                    if fallback_depth > 0 {
                        continue;
                    }

                    // docPr IDs
                    collect_docpr_ids(e, &mut docpr_ids);

                    // Element attributes for doc invariants
                    check_element_invariant_attrs(
                        part_name,
                        e,
                        &mut seen_rev_ids,
                        &mut invariant_facts,
                    );

                    // Scoped doc invariants
                    if matches!(
                        qname,
                        "w:txbxContent" | "w:footnote" | "w:endnote" | "w:comment"
                    ) {
                        scopes.push(InvariantScope::default());
                    } else if let Some(scope) = scopes.last_mut() {
                        match qname {
                            "w:tc" => scope.tc_stack.push(TcCheckState {
                                tbl_depth: 0,
                                has_p: false,
                                last_block_is_tbl: false,
                            }),
                            "w:tbl" => {
                                if let Some(tc) = scope.tc_stack.last_mut() {
                                    if tc.tbl_depth == 0 {
                                        tc.last_block_is_tbl = true;
                                    }
                                    tc.tbl_depth += 1;
                                }
                            }
                            "w:p" => {
                                if let Some(tc) = scope.tc_stack.last_mut()
                                    && tc.tbl_depth == 0
                                {
                                    tc.has_p = true;
                                    tc.last_block_is_tbl = false;
                                }
                            }
                            "w:del" => scope.rev_stack.push(RevTextScope::Del),
                            "w:ins" | "w:moveFrom" | "w:moveTo" => {
                                scope.rev_stack.push(RevTextScope::Ins);
                            }
                            "w:t" if scope.rev_stack.contains(&RevTextScope::Del) => {
                                invariant_facts.push(InvariantFact::Error(format!(
                                    "[STRUCT-DELTEXT] {part_name}: <w:t> inside <w:del> (must use <w:delText>)"
                                )));
                            }
                            "w:delText" if !scope.rev_stack.contains(&RevTextScope::Del) => {
                                invariant_facts.push(InvariantFact::Error(format!(
                                    "[STRUCT-DELTEXT] {part_name}: <w:delText> outside <w:del>"
                                )));
                            }
                            "w:fldChar" => {
                                check_fld_char(part_name, e, scope, &mut invariant_facts);
                            }
                            _ => {}
                        }
                    }

                    // Hyperlinks, bookmarks, and Windows refusal lint triggers
                    match qname {
                        "w:p" => {
                            let idx = next_para_idx;
                            next_para_idx += 1;
                            para_stack.push(idx);
                        }
                        "w:del" | "w:moveFrom" => {
                            if let Some(ref mut link) = active_link {
                                link.del_depth += 1;
                            } else {
                                outer_del_depth += 1;
                            }
                        }
                        "w:txbxContent" => {
                            if let Some(ref mut link) = active_link {
                                link.txbx_depth += 1;
                            }
                        }
                        "w:hyperlink" => {
                            if let Some(ref mut link) = active_link {
                                link.nested_hyperlink_depth += 1;
                            } else {
                                let (r_id, anchor) = extract_hyperlink_attrs(e);
                                active_link = Some(ActiveLink {
                                    index: hyperlinks.len(),
                                    r_id,
                                    anchor,
                                    para_idx: para_stack.last().copied(),
                                    text: String::new(),
                                    nested_hyperlink_depth: 0,
                                    del_depth: outer_del_depth,
                                    txbx_depth: 0,
                                });
                            }
                        }
                        "w:t" => {
                            if let Some(ref link) = active_link
                                && link.del_depth == 0
                                && link.txbx_depth == 0
                                && link.nested_hyperlink_depth == 0
                            {
                                in_hyperlink_t = true;
                            }
                        }
                        "w:bookmarkStart" => handle_bookmark_start(
                            e,
                            para_stack.last().copied(),
                            &mut seen_bm_start_ids,
                            &mut open_bm_starts,
                            &mut bookmark_issues,
                        ),
                        "w:bookmarkEnd" => handle_bookmark_end(
                            e,
                            para_stack.last().copied(),
                            &mut open_bm_starts,
                            &mut bookmark_issues,
                        ),
                        "w:footnotePr" => has_footnote_pr = true,
                        "w:endnotePr" => has_endnote_pr = true,
                        "w:sdt" => {
                            if sdt_content_depth > 0 {
                                nested_sdts.push((
                                    para_stack.last().copied(),
                                    "<w:sdt> nested inside <w:sdtContent>".to_string(),
                                ));
                            }
                        }
                        "w:sdtContent" => sdt_content_depth += 1,
                        "w:numPicBullet" => num_pic_bullet_count += 1,
                        _ => {}
                    }
                }
                Event::Empty(ref e) => {
                    if !saw_first_elem {
                        saw_first_elem = true;
                        missing_root_ignorable = check_root_ignorable(e);
                    }

                    collect_all_rel_ids_and_security(
                        e,
                        &norm,
                        &mut all_rel_ids,
                        &mut macro_content_types,
                        &mut attached_template_rids,
                        &mut image_rel_refs,
                    );

                    if fallback_depth > 0 {
                        continue;
                    }

                    collect_docpr_ids(e, &mut docpr_ids);

                    check_element_invariant_attrs(
                        part_name,
                        e,
                        &mut seen_rev_ids,
                        &mut invariant_facts,
                    );

                    let qn = e.name();
                    let qname = qn.as_ref();

                    if let Some(scope) = scopes.last_mut() {
                        match qname {
                            "w:tc" => invariant_facts.push(InvariantFact::Error(format!(
                                "[STRUCT-TC-NO-P] {part_name}: empty <w:tc/> missing required trailing <w:p>"
                            ))),
                            "w:tbl" => {
                                if let Some(tc) = scope.tc_stack.last_mut()
                                    && tc.tbl_depth == 0
                                {
                                    tc.last_block_is_tbl = true;
                                }
                            }
                            "w:p" => {
                                if let Some(tc) = scope.tc_stack.last_mut()
                                    && tc.tbl_depth == 0
                                {
                                    tc.has_p = true;
                                    tc.last_block_is_tbl = false;
                                }
                            }
                            "w:t" if scope.rev_stack.contains(&RevTextScope::Del) => {
                                invariant_facts.push(InvariantFact::Error(format!(
                                    "[STRUCT-DELTEXT] {part_name}: <w:t/> inside <w:del> (must use <w:delText>)"
                                )));
                            }
                            "w:delText" if !scope.rev_stack.contains(&RevTextScope::Del) => {
                                invariant_facts.push(InvariantFact::Error(format!(
                                    "[STRUCT-DELTEXT] {part_name}: <w:delText/> outside <w:del>"
                                )));
                            }
                            "w:fldChar" => {
                                check_fld_char(part_name, e, scope, &mut invariant_facts);
                            }
                            _ => {}
                        }
                    }

                    match qname {
                        "w:p" => next_para_idx += 1,
                        "w:hyperlink" if active_link.is_none() => {
                            let (r_id, anchor) = extract_hyperlink_attrs(e);
                            hyperlinks.push(ScannedHyperlink {
                                index: hyperlinks.len(),
                                r_id,
                                anchor,
                                text: String::new(),
                                para_idx: para_stack.last().copied(),
                            });
                        }
                        "w:bookmarkStart" => handle_bookmark_start(
                            e,
                            para_stack.last().copied(),
                            &mut seen_bm_start_ids,
                            &mut open_bm_starts,
                            &mut bookmark_issues,
                        ),
                        "w:bookmarkEnd" => handle_bookmark_end(
                            e,
                            para_stack.last().copied(),
                            &mut open_bm_starts,
                            &mut bookmark_issues,
                        ),
                        "w:footnotePr" => has_footnote_pr = true,
                        "w:endnotePr" => has_endnote_pr = true,
                        "w:sdt" if sdt_content_depth > 0 => {
                            nested_sdts.push((
                                para_stack.last().copied(),
                                "<w:sdt/> nested inside <w:sdtContent>".to_string(),
                            ));
                        }
                        "w:numPicBullet" => num_pic_bullet_count += 1,
                        _ => {}
                    }
                }
                Event::Text(ref e) if in_hyperlink_t => {
                    if let Some(ref mut link) = active_link {
                        link.text.push_str(&e.xml10_content());
                    }
                }
                Event::GeneralRef(ref e) if in_hyperlink_t => {
                    if let Some(ref mut link) = active_link
                        && let Ok(t) = wordx_span::decode_general_ref(e)
                    {
                        link.text.push_str(&t);
                    }
                }
                Event::End(ref e) => {
                    let qn = e.name();
                    let qname = qn.as_ref();
                    if qname == "mc:Fallback" {
                        fallback_depth = fallback_depth.saturating_sub(1);
                        continue;
                    }
                    if fallback_depth > 0 {
                        continue;
                    }

                    // Scoped doc invariants end
                    if matches!(
                        qname,
                        "w:txbxContent" | "w:footnote" | "w:endnote" | "w:comment"
                    ) {
                        if scopes.len() > 1
                            && let Some(finished) = scopes.pop()
                            && finished.fld_depth > 0
                        {
                            let label = match qname {
                                "w:txbxContent" => " in text box",
                                "w:footnote" => " in footnote",
                                "w:endnote" => " in endnote",
                                "w:comment" => " in comment",
                                _ => "",
                            };
                            invariant_facts.push(InvariantFact::Error(format!(
                                "[FLD-UNBALANCED] {part_name}: {} unclosed <w:fldChar w:fldCharType=\"begin\"/>{label}",
                                finished.fld_depth
                            )));
                        }
                    } else if let Some(scope) = scopes.last_mut() {
                        match qname {
                            "w:tc" => {
                                if let Some(tc) = scope.tc_stack.pop()
                                    && (!tc.has_p || tc.last_block_is_tbl)
                                {
                                    invariant_facts.push(InvariantFact::Error(format!(
                                        "[STRUCT-TC-NO-P] {part_name}: <w:tc> must end with a <w:p> paragraph"
                                    )));
                                }
                            }
                            "w:tbl" => {
                                if let Some(tc) = scope.tc_stack.last_mut() {
                                    tc.tbl_depth = tc.tbl_depth.saturating_sub(1);
                                }
                            }
                            "w:del" | "w:moveFrom" | "w:ins" | "w:moveTo" => {
                                let _ = scope.rev_stack.pop();
                            }
                            _ => {}
                        }
                    }

                    // Hyperlinks, bookmarks, SDT end
                    match qname {
                        "w:p" => {
                            para_stack.pop();
                        }
                        "w:t" => in_hyperlink_t = false,
                        "w:del" | "w:moveFrom" => {
                            if let Some(ref mut link) = active_link {
                                link.del_depth = link.del_depth.saturating_sub(1);
                            } else {
                                outer_del_depth = outer_del_depth.saturating_sub(1);
                            }
                        }
                        "w:txbxContent" => {
                            if let Some(ref mut link) = active_link {
                                link.txbx_depth = link.txbx_depth.saturating_sub(1);
                            }
                        }
                        "w:hyperlink" => {
                            if let Some(ref mut link) = active_link {
                                if link.nested_hyperlink_depth > 0 {
                                    link.nested_hyperlink_depth -= 1;
                                } else if let Some(finished) = active_link.take() {
                                    hyperlinks.push(ScannedHyperlink {
                                        index: finished.index,
                                        r_id: finished.r_id,
                                        anchor: finished.anchor,
                                        text: finished.text,
                                        para_idx: finished.para_idx,
                                    });
                                }
                            }
                        }
                        "w:sdtContent" => {
                            sdt_content_depth = sdt_content_depth.saturating_sub(1);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        // Flush root-level unclosed fldChar
        if let Some(root) = scopes.first()
            && root.fld_depth > 0
        {
            invariant_facts.push(InvariantFact::Error(format!(
                "[FLD-UNBALANCED] {part_name}: {} unclosed <w:fldChar w:fldCharType=\"begin\"/>",
                root.fld_depth
            )));
        }

        // Flush unpaired bookmark starts
        for (id, name, para_idx) in open_bm_starts {
            let name_suffix = name
                .as_deref()
                .map(|n| format!(" name='{n}'"))
                .unwrap_or_default();
            bookmark_issues.push(BookmarkIssue {
                kind: "unpaired_start".to_string(),
                id: id.clone(),
                name,
                para_idx,
                message: format!(
                    "unpaired <w:bookmarkStart w:id='{id}'{name_suffix}/> without matching <w:bookmarkEnd>"
                ),
            });
        }

        Self {
            normalized_part: norm,
            well_formed_error,
            quick_xml_error,
            missing_root_ignorable,
            hyperlinks,
            bookmark_issues,
            has_footnote_pr,
            has_endnote_pr,
            nested_sdts,
            num_pic_bullet_count,
            docpr_ids,
            all_rel_ids,
            macro_content_types,
            attached_template_rids,
            image_rel_refs,
            invariant_facts,
        }
    }

    /// Evaluates collected paragraph-ID, revision-ID, relationship-reference, table-cell,
    /// deleted-text, and field-character invariants against `rel_ids`, appending identical
    /// diagnostics to `errors`.
    pub fn evaluate_doc_invariants(
        &self,
        part_name: &str,
        rel_ids: Option<(&str, &HashSet<String>)>,
        errors: &mut Vec<String>,
    ) {
        for fact in &self.invariant_facts {
            match fact {
                InvariantFact::Error(msg) => errors.push(msg.clone()),
                InvariantFact::RelRef(val) => {
                    if let Some((rels_part, rels)) = rel_ids
                        && !rels.contains(val.as_str())
                    {
                        errors.push(format!(
                            "{part_name}: missing relationship Id '{val}' in {rels_part}"
                        ));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hyperlinks::{
        find_non_hyperlink_rel_error, validate_hyperlinks, validate_hyperlinks_from_scan,
    };
    use crate::lint::{lint_word_windows_refusal_from_scans, lint_word_windows_refusal_parts};
    use crate::sanitize::{
        audit_media_references, audit_media_references_from_scans, audit_package_security,
        audit_package_security_from_scans, find_duplicate_docpr_ids,
        find_duplicate_docpr_ids_from_scans,
    };
    use wordx_span::verify_well_formed_part_xml;

    #[test]
    fn differential_malformed_and_unbound_namespace_xml() {
        let cases = [
            (
                "unbound_prefix",
                r#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><x:bad/></w:p></w:body></w:document>"#,
            ),
            (
                "mismatched_tag",
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p></w:r></w:body></w:document>"#,
            ),
            (
                "unclosed_tag",
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p></w:body></w:document>"#,
            ),
            (
                "illegal_xml_char",
                "<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body><w:p><w:r><w:t>\u{000B}</w:t></w:r></w:p></w:body></w:document>",
            ),
            ("empty_doc", "   "),
        ];

        for (label, xml) in cases {
            let legacy = verify_well_formed_part_xml(xml)
                .err()
                .map(|e| e.to_string());
            let scan = PartValidationScan::scan("word/document.xml", xml);
            assert_eq!(
                scan.well_formed_error, legacy,
                "well-formed error mismatch for case '{label}'"
            );
            assert!(
                scan.well_formed_error.is_some(),
                "case '{label}' should fail well-formedness"
            );
        }
    }

    #[test]
    fn differential_hyperlinks_bookmarks_and_doc_invariants() {
        let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml"
            xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">
  <w:body>
    <w:p w14:paraId="00000001">
      <w:hyperlink r:id="rId1"><w:r><w:t>Valid</w:t></w:r></w:hyperlink>
      <w:hyperlink r:id="rIdMissing"><w:r><w:t>Missing &amp; Broken</w:t></w:r></w:hyperlink>
      <w:hyperlink r:id=""><w:r><w:t>EmptyRid</w:t></w:r></w:hyperlink>
      <w:hyperlink w:anchor=""><w:r><w:t>EmptyAnchor</w:t></w:r></w:hyperlink>
      <w:hyperlink><w:r><w:t>NoAttrs</w:t></w:r></w:hyperlink>
      <w:hyperlink r:id="rIdImg"><w:r><w:t>WrongType</w:t></w:r></w:hyperlink>
      <w:hyperlink r:id="rIdEmptyTgt"><w:r><w:t>EmptyTarget</w:t></w:r></w:hyperlink>
      <mc:AlternateContent><mc:Fallback>
        <w:hyperlink r:id="rIdFallbackOnly"><w:r><w:t>Ignored</w:t></w:r></w:hyperlink>
        <w:bookmarkStart w:id="99" w:name="fb_only"/>
      </mc:Fallback></mc:AlternateContent>
    </w:p>
    <w:p w14:paraId="80000000">
      <w:bookmarkStart w:id="1" w:name="bm1"/>
      <w:bookmarkStart w:id="1" w:name="bm1_dup"/>
      <w:bookmarkEnd w:id="1"/>
      <w:bookmarkEnd w:id="42"/>
      <w:ins w:id="7" w:author="A"><w:r><w:t>a</w:t></w:r></w:ins>
      <w:del w:id="7" w:author="A"><w:r><w:t>illegal_t</w:t></w:r></w:del>
      <w:r><w:delText>outside_del</w:delText></w:r>
      <w:r><w:fldChar w:fldCharType="end"/></w:r>
      <w:r><w:fldChar w:fldCharType="begin"/></w:r>
    </w:p>
    <w:tbl><w:tr><w:tc/><w:tc><w:tbl><w:tr><w:tc><w:p/></w:tc></w:tr></w:tbl></w:tc></w:tr></w:tbl>
  </w:body>
</w:document>"#;

        let rels_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com" TargetMode="External"/>
  <Relationship Id="rIdImg" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.png"/>
  <Relationship Id="rIdEmptyTgt" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="" TargetMode="External"/>
</Relationships>"#;

        let scan = PartValidationScan::scan("word/document.xml", doc_xml);
        assert!(scan.well_formed_error.is_none());

        let legacy_links = validate_hyperlinks(doc_xml, rels_xml);
        let scan_links = validate_hyperlinks_from_scan(&scan, rels_xml);
        assert_eq!(format!("{scan_links:?}"), format!("{legacy_links:?}"));
        assert_eq!(scan_links.len(), 6);

        let rids: Vec<String> = scan
            .hyperlinks
            .iter()
            .filter_map(|h| h.r_id.clone())
            .collect();
        let non_hlink = find_non_hyperlink_rel_error(&rids, rels_xml);
        assert!(
            non_hlink
                .as_deref()
                .is_some_and(|m| m.contains("non-hyperlink Type"))
        );

        assert_eq!(scan.bookmark_issues.len(), 3);
        let bm_kinds: Vec<(&str, &str)> = scan
            .bookmark_issues
            .iter()
            .map(|i| (i.kind.as_str(), i.id.as_str()))
            .collect();
        assert!(bm_kinds.contains(&("duplicate_id", "1")));
        assert!(bm_kinds.contains(&("unpaired_start", "1")));
        assert!(bm_kinds.contains(&("unpaired_end", "42")));
        assert!(!scan.bookmark_issues.iter().any(|i| i.id == "99"));

        let declared: HashSet<String> = ["rId1", "rIdImg", "rIdEmptyTgt"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let mut inv_errors = Vec::new();
        scan.evaluate_doc_invariants(
            "word/document.xml",
            Some(("word/_rels/document.xml.rels", &declared)),
            &mut inv_errors,
        );
        let joined = inv_errors.join("\n");
        assert!(joined.contains("invalid w14:paraId='80000000'"));
        assert!(joined.contains("duplicate revision w:id='7'"));
        assert!(joined.contains("missing relationship Id 'rIdMissing'"));
        assert!(joined.contains("[STRUCT-DELTEXT] word/document.xml: <w:t> inside <w:del>"));
        assert!(joined.contains("[STRUCT-DELTEXT] word/document.xml: <w:delText> outside <w:del>"));
        assert!(joined.contains("[FLD-UNBALANCED]"));
        assert!(joined.contains("[STRUCT-TC-NO-P] word/document.xml: empty <w:tc/>"));
        assert!(
            joined.contains("[STRUCT-TC-NO-P] word/document.xml: <w:tc> must end with a <w:p>")
        );
    }

    #[test]
    fn differential_refusal_lint_docpr_media_and_security() {
        let ct_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Override PartName="/word/document.xml" ContentType="application/vnd.ms-word.document.macroEnabled.main+xml"/>
</Types>"#;
        let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">
  <w:body>
    <w:p>
      <w:r><w:drawing><wp:inline><wp:docPr id="5" name="Fig1"/><a:blip r:embed="rIdImg1"/><a:blip r:link="rIdTrack"/></wp:inline></w:drawing></w:r>
      <w:sdt><w:sdtContent><w:sdt><w:sdtContent><w:p/></w:sdtContent></w:sdt></w:sdtContent></w:sdt>
      <mc:AlternateContent><mc:Fallback>
        <wp:docPr id="5" name="FallbackIgnored"/>
      </mc:Fallback></mc:AlternateContent>
    </w:p>
    <w:sectPr><w:footnotePr/></w:sectPr>
  </w:body>
</w:document>"#;
        let header_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
       xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing">
  <w:p><w:r><w:drawing><wp:inline><wp:docPr id="5" name="HdrFig"/></wp:inline></w:drawing></w:r></w:p>
</w:hdr>"#;
        let settings_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:v="urn:schemas-microsoft-com:vml"
            xmlns:o="urn:schemas-microsoft-com:office:office">
  <w:attachedTemplate r:id="rIdTpl"/>
  <a:blip r:link="rIdSetBlip"/>
  <v:imagedata o:relid="rIdSetVml"/>
  <w:endnotePr/>
</w:settings>"#;
        let numbering_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:numPicBullet w:numPicBulletId="0"/>
  <w:numPicBullet w:numPicBulletId="1"/>
</w:numbering>"#;
        let custom_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties"
            xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">
  <property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="_MarkAsFinal"><vt:bool>true</vt:bool></property>
</Properties>"#;
        let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdImg1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/used.png"/>
  <Relationship Id="rIdTrack" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="https://tracker.example/pixel.png" TargetMode="External"/>
</Relationships>"#;
        let settings_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdTpl" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/attachedTemplate" Target="https://evil.example/t.dotm" TargetMode="External"/>
  <Relationship Id="rIdSetVml" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://tracker.example/settings-vml.png" TargetMode="External"/>
</Relationships>"#;

        let ct_scan = PartValidationScan::scan("[Content_Types].xml", ct_xml);
        let doc_scan = PartValidationScan::scan("word/document.xml", doc_xml);
        let hdr_scan = PartValidationScan::scan("word/header1.xml", header_xml);
        let set_scan = PartValidationScan::scan("word/settings.xml", settings_xml);
        let num_scan = PartValidationScan::scan("word/numbering.xml", numbering_xml);

        let pkg_parts: Vec<String> = [
            "[Content_Types].xml",
            "word/document.xml",
            "word/header1.xml",
            "word/settings.xml",
            "word/numbering.xml",
            "docProps/custom.xml",
            "word/media/used.png",
            "word/media/unused.png",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();

        // 1. Windows refusal lint
        let legacy_refusal = lint_word_windows_refusal_parts(
            &pkg_parts,
            doc_xml,
            Some(settings_xml),
            Some(numbering_xml),
            Some(custom_xml),
            &[("word/header1.xml", header_xml)],
            true,
        );
        let scan_refusal = lint_word_windows_refusal_from_scans(
            &pkg_parts,
            &doc_scan,
            Some(&set_scan),
            Some(&num_scan),
            Some(custom_xml),
            &[("word/header1.xml", &hdr_scan)],
            true,
        );
        assert_eq!(format!("{scan_refusal:?}"), format!("{legacy_refusal:?}"));
        assert_eq!(scan_refusal.len(), 4);

        // 2. Duplicate docPr IDs
        let legacy_docpr = find_duplicate_docpr_ids(&[
            ("word/document.xml", doc_xml),
            ("word/header1.xml", header_xml),
        ])
        .unwrap();
        let scan_docpr = find_duplicate_docpr_ids_from_scans(&[
            ("word/document.xml", &doc_scan),
            ("word/header1.xml", &hdr_scan),
        ])
        .unwrap();
        assert_eq!(format!("{scan_docpr:?}"), format!("{legacy_docpr:?}"));
        assert_eq!(scan_docpr.len(), 1);
        assert_eq!(scan_docpr[0].id, "5");
        assert_eq!(scan_docpr[0].count, 2);

        // 3. Media audit (non-empty and empty short-circuit)
        let media_parts = vec![
            ("word/media/used.png".to_string(), 100u64),
            ("word/media/unused.png".to_string(), 250u64),
        ];
        let rels_parts = vec![
            ("word/_rels/document.xml.rels", doc_rels),
            ("word/_rels/settings.xml.rels", settings_rels),
        ];
        let legacy_media = audit_media_references(
            &media_parts,
            &[
                ("word/document.xml", doc_xml),
                ("word/header1.xml", header_xml),
            ],
            &rels_parts,
        )
        .unwrap();
        let scan_media = audit_media_references_from_scans(
            &media_parts,
            &[
                ("word/document.xml", &doc_scan),
                ("word/header1.xml", &hdr_scan),
            ],
            &rels_parts,
        )
        .unwrap();
        assert_eq!(
            scan_media.unused_media_parts,
            legacy_media.unused_media_parts
        );
        assert_eq!(
            scan_media.unused_media_bytes,
            legacy_media.unused_media_bytes
        );
        assert_eq!(
            scan_media.referenced_media_parts,
            legacy_media.referenced_media_parts
        );
        assert_eq!(scan_media.unused_media_parts, vec!["word/media/unused.png"]);

        // Short-circuit when media_parts is empty (even with broken XML, it must not scan)
        let empty_media =
            audit_media_references(&[], &[("word/document.xml", "<broken")], &[]).unwrap();
        assert!(empty_media.unused_media_parts.is_empty());
        assert_eq!(empty_media.unused_media_bytes, 0);

        // 4. Security audit
        let legacy_sec = audit_package_security(
            &pkg_parts,
            &[
                ("word/document.xml", doc_xml),
                ("[Content_Types].xml", ct_xml),
                ("word/header1.xml", header_xml),
                ("word/settings.xml", settings_xml),
            ],
            &rels_parts,
        )
        .unwrap();
        let scan_sec = audit_package_security_from_scans(
            &pkg_parts,
            &[
                ("word/document.xml", &doc_scan),
                ("[Content_Types].xml", &ct_scan),
                ("word/header1.xml", &hdr_scan),
                ("word/settings.xml", &set_scan),
            ],
            &rels_parts,
        )
        .unwrap();
        assert_eq!(scan_sec, legacy_sec);
        assert!(!scan_sec.is_clean);
        assert!(scan_sec.findings.iter().any(|f| {
            f.kind == crate::sanitize::SecurityThreatKind::ExternalTemplate
                && f.part == "word/settings.xml"
                && f.rel_id.as_deref() == Some("rIdTpl")
        }));
        assert!(scan_sec.findings.iter().any(|f| {
            f.kind == crate::sanitize::SecurityThreatKind::ExternalTrackingLink
                && f.part == "word/settings.xml"
                && f.rel_id.as_deref() == Some("rIdSetBlip")
        }));
        assert!(scan_sec.findings.iter().any(|f| {
            f.kind == crate::sanitize::SecurityThreatKind::ExternalTrackingLink
                && f.part == "word/settings.xml"
                && f.rel_id.as_deref() == Some("rIdSetVml")
        }));
    }
}
