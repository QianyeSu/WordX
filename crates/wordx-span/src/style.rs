use quick_xml::Reader;
use quick_xml::events::Event;

use crate::{PatchSet, SpanError, escape_xml_attr};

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
    std::str::from_utf8(&attr.value)
        .map(str::to_owned)
        .unwrap_or_else(|_| String::from_utf8_lossy(&attr.value).into_owned())
}

/// Strips any `<w:ins .../>`, `<w:ins>...</w:ins>`, `<w:del .../>`, `<w:del>...</w:del>`
/// markers inside `<w:pPr>` so newly inserted paragraphs do not inherit stale revision IDs.
fn strip_ppr_revisions(ppr_xml: &str) -> Result<String, SpanError> {
    let mut reader = Reader::from_str(ppr_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut rev_depth = 0usize;
    let mut rev_start = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| SpanError::XmlParse {
            offset: ev_start,
            detail: e.to_string(),
        })?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) if matches!(e.name().as_ref(), b"w:ins" | b"w:del") => {
                if rev_depth == 0 {
                    rev_start = ev_start;
                }
                rev_depth += 1;
            }
            Event::End(ref e) if matches!(e.name().as_ref(), b"w:ins" | b"w:del") => {
                if rev_depth > 0 {
                    rev_depth -= 1;
                    if rev_depth == 0 {
                        patches.delete(crate::ByteSpan {
                            start: rev_start,
                            end: ev_end,
                        });
                    }
                }
            }
            Event::Empty(ref e)
                if rev_depth == 0 && matches!(e.name().as_ref(), b"w:ins" | b"w:del") =>
            {
                patches.delete(crate::ByteSpan {
                    start: ev_start,
                    end: ev_end,
                });
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        Ok(ppr_xml.to_string())
    } else {
        patches.apply(ppr_xml)
    }
}

/// Extracts `<w:pPr>...</w:pPr>` (with revision markers cleaned) and the dominant
/// normal run style from a single `<w:p>...</w:p>` XML fragment.
pub fn extract_para_style_template(para_xml: &str) -> ParaStyleTemplate {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut p_pr_xml = String::new();
    let mut ppr_depth = 0usize;
    let mut ppr_start = 0usize;

    let mut in_run = false;
    let mut in_rpr = false;
    let mut run_is_special = false;
    let mut run_is_super = false;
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
                if qn.as_ref() == b"w:pPr" && p_pr_xml.is_empty() {
                    if ppr_depth == 0 {
                        ppr_start = ev_start;
                    }
                    ppr_depth += 1;
                } else if ppr_depth > 0 && qn.as_ref() == b"w:pPr" {
                    ppr_depth += 1;
                } else if ppr_depth == 0 {
                    match qn.as_ref() {
                        b"w:r" if found_run_style.is_none() => {
                            in_run = true;
                            in_rpr = false;
                            run_is_special = false;
                            run_is_super = false;
                            has_wt = false;
                            candidate_style = RunStyle::default();
                        }
                        b"w:rPr" if in_run => in_rpr = true,
                        b"w:t" if in_run => has_wt = true,
                        b"w:fldChar" | b"w:instrText" | b"w:drawing" | b"w:commentReference"
                            if in_run =>
                        {
                            run_is_special = true;
                        }
                        _ => {}
                    }
                }
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                if ppr_depth == 0 && in_run && in_rpr {
                    match qn.as_ref() {
                        b"w:rFonts" => {
                            let mut ea = None;
                            for a in e.attributes().flatten() {
                                match a.key.as_ref() {
                                    b"w:ascii" | b"w:hAnsi" => {
                                        let v = attr_str(&a);
                                        if !v.is_empty() {
                                            candidate_style.font = v;
                                        }
                                    }
                                    b"w:eastAsia" => {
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
                        b"w:sz" => {
                            for a in e.attributes().flatten() {
                                if a.key.as_ref() == b"w:val" {
                                    if let Ok(v) = attr_str(&a).parse::<u16>() {
                                        candidate_style.size_half_pt = v;
                                    }
                                }
                            }
                        }
                        b"w:color" => {
                            for a in e.attributes().flatten() {
                                if a.key.as_ref() == b"w:val" {
                                    let v = attr_str(&a);
                                    if !v.eq_ignore_ascii_case("auto") && !v.is_empty() {
                                        candidate_style.color = Some(v);
                                    }
                                }
                            }
                        }
                        b"w:vertAlign" => {
                            for a in e.attributes().flatten() {
                                if a.key.as_ref() == b"w:val" && attr_str(&a) == "superscript" {
                                    run_is_super = true;
                                }
                            }
                        }
                        _ => {}
                    }
                } else if ppr_depth == 0 && in_run {
                    if matches!(
                        qn.as_ref(),
                        b"w:fldChar" | b"w:drawing" | b"w:commentReference"
                    ) {
                        run_is_special = true;
                    } else if qn.as_ref() == b"w:t" {
                        has_wt = true;
                    }
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == b"w:pPr" && ppr_depth > 0 {
                    ppr_depth -= 1;
                    if ppr_depth == 0 && p_pr_xml.is_empty() {
                        let raw = &para_xml[ppr_start..ev_end];
                        p_pr_xml = strip_ppr_revisions(raw).unwrap_or_else(|_| raw.to_string());
                    }
                } else if qn.as_ref() == b"w:rPr" && in_run {
                    in_rpr = false;
                } else if qn.as_ref() == b"w:r" && in_run {
                    in_run = false;
                    if has_wt && !run_is_special && !run_is_super && found_run_style.is_none() {
                        found_run_style = Some(candidate_style.clone());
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

/// Injects `<w:ins .../>` (or `<w:del .../>`) inside `<w:pPr><w:rPr>...</w:rPr></w:pPr>`.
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
    if let Some(pos) = p_pr_xml.find("<w:rPr>") {
        let idx = pos + "<w:rPr>".len();
        return format!("{}{}{}", &p_pr_xml[..idx], marker, &p_pr_xml[idx..]);
    }
    if let Some(pos) = p_pr_xml.find("<w:rPr/>") {
        let end = pos + "<w:rPr/>".len();
        return format!(
            "{}<w:rPr>{marker}</w:rPr>{}",
            &p_pr_xml[..pos],
            &p_pr_xml[end..]
        );
    }
    if let Some(pos) = p_pr_xml.rfind("</w:pPr>") {
        return format!(
            "{}<w:rPr>{marker}</w:rPr>{}",
            &p_pr_xml[..pos],
            &p_pr_xml[pos..]
        );
    }
    format!("<w:pPr><w:rPr>{marker}</w:rPr></w:pPr>")
}
