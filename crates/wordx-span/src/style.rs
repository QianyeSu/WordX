use quick_xml::Reader;
use quick_xml::events::Event;

use crate::{ByteSpan, PatchSet, SpanError, escape_xml_attr};

/// Character-level style attributes extracted from a paragraph's runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunStyle {
    pub font: String,
    pub east_asia_font: Option<String>,
    pub size_half_pt: u16,
    pub color: Option<String>,
}

impl Default for RunStyle {
    fn default() -> Self {
        Self {
            font: "Times New Roman".to_string(),
            east_asia_font: Some("宋体".to_string()),
            size_half_pt: 24,
            color: None,
        }
    }
}

/// Inherited paragraph + default run style extracted from a template paragraph.
#[derive(Debug, Clone, Default)]
pub struct ParaStyleTemplate {
    pub p_pr_xml: String,
    pub run_style: RunStyle,
}

fn attr_str(attr: &quick_xml::events::attributes::Attribute<'_>) -> String {
    crate::decode_attr_value(attr)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_else(|_| attr.value.to_string())
}

/// Strips `<w:ins>`/`<w:del>`/`<w:moveFrom>`/`<w:moveTo>` and optionally `<w:pPrChange>`/`<w:sectPr>`
/// children inside `<w:pPr>` without mutating preserved `<w:pPrChange>` snapshots,
/// collapsing an empty `<w:pPr></w:pPr>` or `<w:pPr/>` to an empty string when `collapse_empty` is set.
fn strip_ppr_children(
    ppr_xml: &str,
    strip_ppr_change: bool,
    strip_sect_pr: bool,
    collapse_empty: bool,
) -> Result<String, SpanError> {
    if ppr_xml.trim().is_empty() {
        return Ok(String::new());
    }
    let mut reader = Reader::from_str(ppr_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut elem_depth = 0usize;
    let mut ppr_change_depth = 0usize;
    let mut strip_target_depth: Option<usize> = None;
    let mut strip_start = 0usize;
    let mut has_remaining_child = false;
    let mut saw_root = false;

    let should_strip = |name: &str| -> bool {
        matches!(name, "w:ins" | "w:del" | "w:moveFrom" | "w:moveTo")
            || (strip_ppr_change && name == "w:pPrChange")
            || (strip_sect_pr && name == "w:sectPr")
    };

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| SpanError::XmlParse {
            offset: ev_start,
            detail: e.to_string(),
        })?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if elem_depth == 0 {
                    if e.name().as_ref() == "w:pPr" {
                        saw_root = true;
                    }
                    elem_depth = 1;
                    continue;
                }
                let qn = e.name();
                let name = qn.as_ref();
                if strip_target_depth.is_none() {
                    if ppr_change_depth > 0 {
                        if name == "w:pPrChange" {
                            ppr_change_depth += 1;
                        }
                    } else if should_strip(name) {
                        strip_target_depth = Some(elem_depth);
                        strip_start = ev_start;
                    } else {
                        if elem_depth == 1 {
                            has_remaining_child = true;
                        }
                        if name == "w:pPrChange" {
                            ppr_change_depth = 1;
                        }
                    }
                }
                elem_depth += 1;
            }
            Event::End(ref e) => {
                if elem_depth == 0 {
                    continue;
                }
                elem_depth -= 1;
                if strip_target_depth == Some(elem_depth) {
                    strip_target_depth = None;
                    patches.delete(crate::ByteSpan {
                        start: strip_start,
                        end: ev_end,
                    });
                } else if ppr_change_depth > 0 && e.name().as_ref() == "w:pPrChange" {
                    ppr_change_depth -= 1;
                }
            }
            Event::Empty(ref e) => {
                if elem_depth == 0 {
                    if e.name().as_ref() == "w:pPr" {
                        return Ok(if collapse_empty {
                            String::new()
                        } else {
                            ppr_xml.to_string()
                        });
                    }
                    return Ok(ppr_xml.to_string());
                }
                if strip_target_depth.is_some() || ppr_change_depth > 0 {
                    continue;
                }
                if should_strip(e.name().as_ref()) {
                    patches.delete(crate::ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                } else if elem_depth == 1 {
                    has_remaining_child = true;
                }
            }
            Event::Text(ref t) => {
                if elem_depth == 1
                    && strip_target_depth.is_none()
                    && ppr_change_depth == 0
                    && !t.as_ref().bytes().all(|b| b.is_ascii_whitespace())
                {
                    has_remaining_child = true;
                }
            }
            Event::CData(_) | Event::GeneralRef(_) | Event::Comment(_) => {
                if elem_depth == 1 && strip_target_depth.is_none() && ppr_change_depth == 0 {
                    has_remaining_child = true;
                }
            }
            _ => {}
        }
    }

    if collapse_empty && saw_root && !has_remaining_child {
        return Ok(String::new());
    }
    if patches.is_empty() {
        Ok(ppr_xml.to_string())
    } else {
        patches.apply(ppr_xml)
    }
}

/// Strips `<w:ins>`, `<w:del>`, `<w:moveFrom>`, `<w:moveTo>`, and `<w:pPrChange>` markers
/// inside `<w:pPr>` so template paragraphs do not inherit stale revision IDs, while keeping
/// `<w:sectPr>` intact for in-place callers (e.g., `edit_split_paragraph`).
fn strip_ppr_revisions(ppr_xml: &str) -> Result<String, SpanError> {
    strip_ppr_children(ppr_xml, true, false, false)
}

/// Strips only `<w:ins>`, `<w:del>`, `<w:moveFrom>`, and `<w:moveTo>` inside `<w:pPr>`,
/// preserving both `<w:sectPr>` and `<w:pPrChange>` for in-place paragraph revision marking
/// (e.g. tracked deletion).
pub fn strip_ppr_ins_del(ppr_xml: &str) -> String {
    strip_ppr_children(ppr_xml, false, false, false).unwrap_or_else(|_| ppr_xml.to_string())
}

/// Strips `<w:ins>`, `<w:del>`, `<w:moveFrom>`, `<w:moveTo>`, `<w:pPrChange>`, and `<w:sectPr>`
/// from a `<w:pPr>` fragment so newly inserted/cloned paragraphs never duplicate section breaks
/// or revision snapshots.
pub fn strip_cloned_ppr_artifacts(ppr_xml: &str) -> String {
    strip_ppr_children(ppr_xml, true, true, true).unwrap_or_default()
}

/// Extracts paragraph + run template for newly inserted/cloned paragraphs, stripping
/// `<w:ins>`, `<w:del>`, `<w:moveFrom>`, `<w:moveTo>`, `<w:pPrChange>`, and `<w:sectPr>`
/// from `p_pr_xml`.
pub fn extract_cloned_para_style_template(para_xml: &str) -> ParaStyleTemplate {
    let mut tpl = extract_para_style_template(para_xml);
    tpl.p_pr_xml = strip_cloned_ppr_artifacts(&tpl.p_pr_xml);
    tpl
}

fn apply_rpr_style_elem(
    qname: &str,
    e: &quick_xml::events::BytesStart<'_>,
    candidate_style: &mut RunStyle,
    run_is_vert_align: &mut bool,
) {
    match qname {
        "w:rFonts" => {
            let mut ea = None;
            for a in e.attributes().flatten() {
                match a.key.as_ref() {
                    "w:ascii" | "w:hAnsi" => {
                        let v = attr_str(&a);
                        if !v.is_empty() {
                            candidate_style.font = v;
                        }
                    }
                    "w:eastAsia" => {
                        let v = attr_str(&a);
                        if !v.is_empty() {
                            ea = Some(v);
                        }
                    }
                    _ => {}
                }
            }
            if ea.is_some() {
                candidate_style.east_asia_font = ea;
            }
        }
        "w:sz" => {
            for a in e.attributes().flatten() {
                if a.key.as_ref() == "w:val"
                    && let Ok(v) = attr_str(&a).trim().parse::<u16>()
                {
                    candidate_style.size_half_pt = v;
                }
            }
        }
        "w:color" => {
            for a in e.attributes().flatten() {
                if a.key.as_ref() == "w:val" {
                    let v = attr_str(&a);
                    if !v.eq_ignore_ascii_case("auto") && !v.is_empty() {
                        candidate_style.color = Some(v);
                    }
                }
            }
        }
        "w:vertAlign" => {
            for a in e.attributes().flatten() {
                if a.key.as_ref() == "w:val" {
                    let val = attr_str(&a);
                    let trimmed = val.trim();
                    if trimmed.eq_ignore_ascii_case("superscript")
                        || trimmed.eq_ignore_ascii_case("subscript")
                    {
                        *run_is_vert_align = true;
                    }
                }
            }
        }
        _ => {}
    }
}

/// Extracts `<w:pPr>...</w:pPr>` (with revision markers cleaned) and the dominant
/// normal run style from a single `<w:p>...</w:p>` XML fragment.
pub fn extract_para_style_template(para_xml: &str) -> ParaStyleTemplate {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut p_pr_xml = String::new();
    let mut p_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut ppr_start = 0usize;

    let mut in_run = false;
    let mut rpr_depth = 0usize;
    let mut rpr_change_depth = 0usize;
    let mut run_is_special = false;
    let mut run_is_vert_align = false;
    let mut has_wt = false;
    let mut candidate_style = RunStyle::default();
    let mut found_run_style: Option<RunStyle> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(e) => e,
        };
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Start(ref e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qname == "w:p" {
                    p_depth += 1;
                    continue;
                }
                if p_depth != 1 {
                    continue;
                }
                if qname == "w:pPr" && p_pr_xml.is_empty() {
                    if ppr_depth == 0 {
                        ppr_start = ev_start;
                    }
                    ppr_depth += 1;
                } else if ppr_depth > 0 && qname == "w:pPr" {
                    ppr_depth += 1;
                } else if ppr_depth == 0 {
                    if matches!(qname, "w:del" | "w:moveFrom") {
                        del_depth += 1;
                        continue;
                    }
                    if del_depth > 0 {
                        continue;
                    }
                    if in_run && rpr_depth > 0 && rpr_change_depth == 0 && qname != "w:rPrChange" {
                        apply_rpr_style_elem(
                            qname,
                            e,
                            &mut candidate_style,
                            &mut run_is_vert_align,
                        );
                    }
                    match qname {
                        "w:r" if found_run_style.is_none() => {
                            in_run = true;
                            rpr_depth = 0;
                            rpr_change_depth = 0;
                            run_is_special = false;
                            run_is_vert_align = false;
                            has_wt = false;
                            candidate_style = RunStyle::default();
                        }
                        "w:rPrChange" if in_run => {
                            rpr_change_depth += 1;
                        }
                        "w:rPr" if in_run && rpr_change_depth == 0 => {
                            rpr_depth += 1;
                        }
                        "w:t" if in_run => has_wt = true,
                        "w:fldChar" | "w:instrText" | "w:drawing" | "w:commentReference"
                            if in_run =>
                        {
                            run_is_special = true;
                        }
                        _ => {}
                    }
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || p_depth != 1 || del_depth > 0 {
                    continue;
                }
                let qn = e.name();
                let qname = qn.as_ref();
                if ppr_depth == 0 && in_run && rpr_depth > 0 && rpr_change_depth == 0 {
                    apply_rpr_style_elem(qname, e, &mut candidate_style, &mut run_is_vert_align);
                } else if ppr_depth == 0 && in_run {
                    if matches!(qname, "w:fldChar" | "w:drawing" | "w:commentReference") {
                        run_is_special = true;
                    } else if qname == "w:t" {
                        has_wt = true;
                    }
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
                if qname == "w:p" {
                    p_depth = p_depth.saturating_sub(1);
                    if p_depth == 0 {
                        break;
                    }
                    continue;
                }
                if p_depth != 1 {
                    continue;
                }
                if qname == "w:pPr" && ppr_depth > 0 {
                    ppr_depth -= 1;
                    if ppr_depth == 0 && p_pr_xml.is_empty() {
                        let raw = &para_xml[ppr_start..ev_end];
                        p_pr_xml = strip_ppr_revisions(raw).unwrap_or_else(|_| raw.to_string());
                    }
                } else if ppr_depth == 0 && matches!(qname, "w:del" | "w:moveFrom") {
                    del_depth = del_depth.saturating_sub(1);
                } else if del_depth == 0 {
                    if qname == "w:rPrChange" && in_run {
                        rpr_change_depth = rpr_change_depth.saturating_sub(1);
                    } else if qname == "w:rPr" && in_run && rpr_change_depth == 0 {
                        rpr_depth = rpr_depth.saturating_sub(1);
                    } else if qname == "w:r" && in_run {
                        in_run = false;
                        rpr_depth = 0;
                        rpr_change_depth = 0;
                        if has_wt
                            && !run_is_special
                            && !run_is_vert_align
                            && found_run_style.is_none()
                        {
                            found_run_style = Some(candidate_style.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    ParaStyleTemplate {
        p_pr_xml,
        run_style: found_run_style.unwrap_or_default(),
    }
}

/// Injects `<w:ins .../>` (or `<w:del .../>`) inside the top-level `<w:pPr><w:rPr>...</w:rPr></w:pPr>`
/// using XML depth tracking so `<w:pPrChange>` / `<mc:Fallback>` snapshots are skipped and
/// newly created `<w:rPr>` elements precede `<w:sectPr>` and `<w:pPrChange>` in `CT_PPr` order.
pub fn inject_ppr_revision_marker(
    p_pr_xml: &str,
    tag: &str,
    id: u64,
    author: &str,
    date_iso: &str,
) -> String {
    let marker = format!(
        r#"<w:{tag} w:id="{id}" w:author="{}" w:date="{}"/>"#,
        escape_xml_attr(author),
        escape_xml_attr(date_iso)
    );
    if p_pr_xml.trim().is_empty() {
        return format!("<w:pPr><w:rPr>{marker}</w:rPr></w:pPr>");
    }

    let mut reader = Reader::from_str(p_pr_xml);
    reader.config_mut().trim_text(false);

    let mut elem_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut ppr_change_depth = 0usize;
    let mut saw_ppr_root = false;
    let mut top_rpr_open_end: Option<usize> = None;
    let mut top_rpr_empty_span: Option<ByteSpan> = None;
    let mut first_tail_pos: Option<usize> = None;
    let mut ppr_close_pos: Option<usize> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(e) => e,
        };
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    elem_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    elem_depth += 1;
                    continue;
                }
                if elem_depth == 0 {
                    if qn.as_ref() == "w:pPr" {
                        saw_ppr_root = true;
                    }
                    elem_depth = 1;
                    continue;
                }
                if ppr_change_depth > 0 {
                    if qn.as_ref() == "w:pPrChange" {
                        ppr_change_depth += 1;
                    }
                    elem_depth += 1;
                    continue;
                }
                if saw_ppr_root && elem_depth == 1 {
                    match qn.as_ref() {
                        "w:rPr" => {
                            top_rpr_open_end.get_or_insert(ev_end);
                        }
                        "w:sectPr" => {
                            first_tail_pos.get_or_insert(ev_start);
                        }
                        "w:pPrChange" => {
                            first_tail_pos.get_or_insert(ev_start);
                            ppr_change_depth = 1;
                        }
                        _ => {}
                    }
                }
                elem_depth += 1;
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if fallback_depth > 0 || ppr_change_depth > 0 {
                    continue;
                }
                if elem_depth == 0 {
                    if qn.as_ref() == "w:pPr" {
                        let open = p_pr_xml[ev_start..ev_end.saturating_sub(2)].trim_end();
                        return format!(
                            "{}{open}><w:rPr>{marker}</w:rPr></w:pPr>{}",
                            &p_pr_xml[..ev_start],
                            &p_pr_xml[ev_end..]
                        );
                    }
                    break;
                }
                if saw_ppr_root && elem_depth == 1 {
                    match qn.as_ref() {
                        "w:rPr" => {
                            top_rpr_empty_span.get_or_insert(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                        }
                        "w:sectPr" | "w:pPrChange" => {
                            first_tail_pos.get_or_insert(ev_start);
                        }
                        _ => {}
                    }
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if elem_depth == 0 {
                    continue;
                }
                elem_depth -= 1;
                if fallback_depth > 0 {
                    if qn.as_ref() == "mc:Fallback" {
                        fallback_depth -= 1;
                    }
                    continue;
                }
                if ppr_change_depth > 0 {
                    if qn.as_ref() == "w:pPrChange" {
                        ppr_change_depth -= 1;
                    }
                    continue;
                }
                if saw_ppr_root && elem_depth == 0 && qn.as_ref() == "w:pPr" {
                    ppr_close_pos = Some(ev_start);
                    break;
                }
            }
            _ => {}
        }
    }

    if let Some(idx) = top_rpr_open_end {
        return format!("{}{}{}", &p_pr_xml[..idx], marker, &p_pr_xml[idx..]);
    }
    if let Some(sp) = top_rpr_empty_span {
        let open = p_pr_xml[sp.start..sp.end.saturating_sub(2)].trim_end();
        return format!(
            "{}{open}>{marker}</w:rPr>{}",
            &p_pr_xml[..sp.start],
            &p_pr_xml[sp.end..]
        );
    }
    if let Some(pos) = first_tail_pos.or(ppr_close_pos) {
        return format!(
            "{}<w:rPr>{marker}</w:rPr>{}",
            &p_pr_xml[..pos],
            &p_pr_xml[pos..]
        );
    }
    format!("<w:pPr><w:rPr>{marker}</w:rPr></w:pPr>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_para_style_template_ignores_nested_rpr_inside_rpr_change() {
        let para_xml = concat!(
            r#"<w:p>"#,
            r#"<w:pPr><w:pStyle w:val="BodyText"/></w:pPr>"#,
            r#"<w:r><w:rPr>"#,
            r#"<w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:eastAsia="宋体"/>"#,
            r#"<w:rPrChange w:id="7" w:author="Editor" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="微软雅黑"/><w:sz w:val="18"/><w:color w:val="FF0000"/><w:vertAlign w:val="superscript"/></w:rPr>"#,
            r#"</w:rPrChange>"#,
            r#"<w:sz w:val="24"/>"#,
            r#"</w:rPr><w:t>Body text</w:t></w:r>"#,
            r#"</w:p>"#,
        );

        let tpl = extract_para_style_template(para_xml);
        assert_eq!(tpl.run_style.font, "Times New Roman");
        assert_eq!(tpl.run_style.east_asia_font.as_deref(), Some("宋体"));
        assert_eq!(tpl.run_style.size_half_pt, 24);
        assert_eq!(tpl.run_style.color, None);
    }

    #[test]
    fn strip_ppr_revisions_and_cloned_artifacts_handle_sectpr_and_ppr_change() {
        let para_xml = concat!(
            r#"<w:p>"#,
            r#"<w:pPr>"#,
            r#"<w:pStyle w:val="BodyText"/>"#,
            r#"<w:rPr><w:ins w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"/></w:rPr>"#,
            r#"<w:sectPr><w:pgSz w:w="11906"/></w:sectPr>"#,
            r#"<w:pPrChange w:id="2" w:author="A" w:date="2026-01-01T00:00:00Z"><w:pPr><w:pStyle w:val="Normal"/><w:sectPr><w:pgSz w:w="9999"/></w:sectPr></w:pPr></w:pPrChange>"#,
            r#"</w:pPr>"#,
            r#"<w:r><w:t>Section end</w:t></w:r>"#,
            r#"</w:p>"#,
        );

        let in_place_tpl = extract_para_style_template(para_xml);
        assert!(in_place_tpl.p_pr_xml.contains(r#"w:val="BodyText""#));
        assert!(in_place_tpl.p_pr_xml.contains("<w:sectPr>"));
        assert!(!in_place_tpl.p_pr_xml.contains("<w:ins"));
        assert!(!in_place_tpl.p_pr_xml.contains("<w:pPrChange"));
        assert!(!in_place_tpl.p_pr_xml.contains("9999"));

        let cloned_tpl = extract_cloned_para_style_template(para_xml);
        assert!(cloned_tpl.p_pr_xml.contains(r#"w:val="BodyText""#));
        assert!(!cloned_tpl.p_pr_xml.contains("<w:sectPr"));
        assert!(!cloned_tpl.p_pr_xml.contains("<w:pPrChange"));
        assert!(!cloned_tpl.p_pr_xml.contains("<w:ins"));

        let sole_sect_ppr = r#"<w:pPr><w:sectPr><w:pgSz w:w="11906"/></w:sectPr><w:pPrChange w:id="3" w:author="B" w:date="2026-01-01T00:00:00Z"><w:pPr/></w:pPrChange></w:pPr>"#;
        assert_eq!(strip_cloned_ppr_artifacts(sole_sect_ppr), "");

        let raw_ppr = &para_xml[para_xml.find("<w:pPr>").unwrap()
            ..para_xml.rfind("</w:pPr>").unwrap() + "</w:pPr>".len()];
        let preserved_for_del = strip_ppr_ins_del(raw_ppr);
        assert!(
            !preserved_for_del.contains("<w:ins"),
            "raw_ppr={raw_ppr}\npreserved_for_del={preserved_for_del}"
        );
        assert!(preserved_for_del.contains("<w:sectPr>"));
        assert!(preserved_for_del.contains(r#"<w:pPrChange w:id="2""#));
    }

    #[test]
    fn inject_ppr_revision_marker_enforces_depth_and_ct_ppr_order() {
        // 1. Self-closing <w:pPr/> expands cleanly.
        let from_self_closing =
            inject_ppr_revision_marker("<w:pPr/>", "ins", 1, "Alice", "2026-01-01T00:00:00Z");
        assert_eq!(
            from_self_closing,
            r#"<w:pPr><w:rPr><w:ins w:id="1" w:author="Alice" w:date="2026-01-01T00:00:00Z"/></w:rPr></w:pPr>"#
        );

        // 2. Top-level <w:rPr/> precedes <w:pPrChange><w:pPr><w:rPr><w:b/></w:rPr></w:pPr></w:pPrChange>:
        // must expand the top-level <w:rPr/> and leave the <w:pPrChange> snapshot untouched.
        let with_empty_top_and_change = concat!(
            r#"<w:pPr><w:rPr/>"#,
            r#"<w:pPrChange w:id="9" w:author="Bob" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:pPr><w:rPr><w:b/></w:rPr></w:pPr>"#,
            r#"</w:pPrChange></w:pPr>"#,
        );
        let out_empty = inject_ppr_revision_marker(
            with_empty_top_and_change,
            "ins",
            2,
            "Alice",
            "2026-01-02T00:00:00Z",
        );
        assert!(out_empty.starts_with(
            r#"<w:pPr><w:rPr><w:ins w:id="2" w:author="Alice" w:date="2026-01-02T00:00:00Z"/></w:rPr><w:pPrChange"#
        ));
        assert!(out_empty.contains(r#"<w:pPr><w:rPr><w:b/></w:rPr></w:pPr>"#));

        // 3. No top-level <w:rPr>, both <w:sectPr> and <w:pPrChange> (with nested <w:rPr>) present:
        // must insert <w:rPr> before <w:sectPr> and <w:pPrChange>, never inside <w:pPrChange>.
        let with_sect_and_change = concat!(
            r#"<w:pPr><w:pStyle w:val="Normal"/>"#,
            r#"<w:sectPr><w:pgSz w:w="11906"/></w:sectPr>"#,
            r#"<w:pPrChange w:id="9" w:author="Bob" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:pPr><w:rPr><w:b/></w:rPr></w:pPr>"#,
            r#"</w:pPrChange></w:pPr>"#,
        );
        let out_sect = inject_ppr_revision_marker(
            with_sect_and_change,
            "del",
            3,
            "Alice",
            "2026-01-02T00:00:00Z",
        );
        let rpr_pos = out_sect.find("<w:rPr><w:del ").unwrap();
        let sect_pos = out_sect.find("<w:sectPr>").unwrap();
        let change_pos = out_sect.find("<w:pPrChange").unwrap();
        assert!(rpr_pos < sect_pos && sect_pos < change_pos, "{out_sect}");
        assert!(out_sect.contains(r#"<w:pPr><w:rPr><w:b/></w:rPr></w:pPr></w:pPrChange>"#));

        // 4. <mc:Fallback> containing <w:rPr> must be skipped.
        let with_fallback = concat!(
            r#"<w:pPr><mc:AlternateContent><mc:Choice Requires="w14"><w:pStyle w:val="Body"/></mc:Choice>"#,
            r#"<mc:Fallback><w:rPr><w:i/></w:rPr></mc:Fallback></mc:AlternateContent>"#,
            r#"<w:pPrChange w:id="4" w:author="Old" w:date="2026-01-01T00:00:00Z"><w:pPr/></w:pPrChange></w:pPr>"#,
        );
        let out_fb =
            inject_ppr_revision_marker(with_fallback, "ins", 5, "Alice", "2026-01-02T00:00:00Z");
        assert!(out_fb.contains(r#"<mc:Fallback><w:rPr><w:i/></w:rPr></mc:Fallback>"#));
        assert!(out_fb.find("<w:rPr><w:ins ").unwrap() < out_fb.find("<w:pPrChange").unwrap());
    }

    #[test]
    fn issue_424_style_extracts_top_level_active_non_vertalign_and_preserves_ppr_change() {
        // 1. Restricts to p_depth == 1 and fallback_depth == 0, skips <w:del>, <w:moveFrom>,
        //    and <w:vertAlign w:val="subscript"/>, and decodes entities via decode_attr_value.
        let para_xml = concat!(
            r#"<w:p>"#,
            r#"<mc:AlternateContent>"#,
            r#"<mc:Choice Requires="wps"><w:r><w:drawing><w:txbxContent><w:p><w:pPr><w:pStyle w:val="BoxStyle"/></w:pPr><w:r><w:rPr><w:rFonts w:ascii="Courier New"/><w:sz w:val="16"/></w:rPr><w:t>Box</w:t></w:r></w:p></w:txbxContent></w:drawing></w:r></mc:Choice>"#,
            r#"<mc:Fallback><w:pPr><w:pStyle w:val="FallbackStyle"/></w:pPr><w:r><w:rPr><w:rFonts w:ascii="Impact"/></w:rPr><w:t>Fb</w:t></w:r></mc:Fallback>"#,
            r#"</mc:AlternateContent>"#,
            r#"<w:del w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:rPr><w:rFonts w:ascii="Comic Sans MS"/><w:color w:val="FF0000"/></w:rPr><w:t>Deleted</w:t></w:r></w:del>"#,
            r#"<w:moveFrom w:id="2" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:rPr><w:rFonts w:ascii="Verdana"/><w:sz w:val="14"/></w:rPr><w:t>Moved</w:t></w:r></w:moveFrom>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Symbol"/><w:vertAlign w:val="subscript"/></w:rPr><w:t>2</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Times&#x20;New&#x20;Roman" w:hAnsi="Times&#x20;New&#x20;Roman" w:eastAsia="&#x5B8B;&#x4F53;"/><w:sz w:val="24"/></w:rPr><w:t>Active</w:t></w:r>"#,
            r#"</w:p>"#,
        );
        let tpl = extract_para_style_template(para_xml);
        assert_eq!(tpl.p_pr_xml, "");
        assert_eq!(tpl.run_style.font, "Times New Roman");
        assert_eq!(tpl.run_style.east_asia_font.as_deref(), Some("宋体"));
        assert_eq!(tpl.run_style.size_half_pt, 24);
        assert_eq!(tpl.run_style.color, None);

        // 2. strip_ppr_children strips <w:moveFrom>/<w:moveTo> without mutating <w:pPrChange>.
        let ppr = concat!(
            r#"<w:pPr>"#,
            r#"<w:rPr>"#,
            r#"<w:ins w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z"/>"#,
            r#"<w:moveFrom w:id="2" w:author="A" w:date="2026-01-01T00:00:00Z"/>"#,
            r#"<w:moveTo w:id="3" w:author="A" w:date="2026-01-01T00:00:00Z"/>"#,
            r#"</w:rPr>"#,
            r#"<w:pPrChange w:id="4" w:author="Old" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:pPr><w:rPr><w:ins w:id="9" w:author="X" w:date="2026-01-01T00:00:00Z"/><w:moveFrom w:id="10" w:author="X" w:date="2026-01-01T00:00:00Z"/></w:rPr></w:pPr>"#,
            r#"</w:pPrChange>"#,
            r#"</w:pPr>"#,
        );
        let kept_change = strip_ppr_ins_del(ppr);
        assert!(
            kept_change.starts_with(r#"<w:pPr><w:rPr></w:rPr><w:pPrChange"#),
            "{kept_change}"
        );
        assert!(
            kept_change.contains(r#"<w:ins w:id="9""#),
            "must not mutate pPrChange: {kept_change}"
        );
        assert!(
            kept_change.contains(r#"<w:moveFrom w:id="10""#),
            "must not mutate pPrChange: {kept_change}"
        );

        let cleaned = strip_cloned_ppr_artifacts(ppr);
        assert!(!cleaned.contains("w:moveFrom") && !cleaned.contains("w:moveTo"));
        assert!(!cleaned.contains("w:pPrChange"));
    }
}
