use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{ByteSpan, PatchSet, escape_xml_attr};

use crate::ReviewError;

/// Metadata extracted from `docProps/core.xml` and `docProps/app.xml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetadataReport {
    pub creator: Option<String>,
    pub last_modified_by: Option<String>,
    pub title: Option<String>,
    pub subject: Option<String>,
    pub description: Option<String>,
    pub keywords: Option<String>,
    pub category: Option<String>,
    pub content_status: Option<String>,
    pub revision: Option<String>,
    pub created: Option<String>,
    pub modified: Option<String>,
    pub company: Option<String>,
    pub manager: Option<String>,
    pub template: Option<String>,
    pub application: Option<String>,
    pub hyperlink_base: Option<String>,
    pub has_identifying_metadata: bool,
}

/// Summary of privacy sanitization applied across OOXML parts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SanitizeReport {
    pub core_fields_cleared: Vec<String>,
    pub app_fields_cleared: Vec<String>,
    pub authors_anonymized: usize,
    pub rsids_removed: usize,
}

struct ScannedAttr<'a> {
    name: &'a str,
    ws_start: usize,
    val_start: usize,
    val_end: usize,
    attr_end: usize,
}

fn scan_tag_attributes(tag: &str) -> Vec<ScannedAttr<'_>> {
    let bytes = tag.as_bytes();
    let mut attrs = Vec::new();
    if !tag.starts_with('<') || !tag.ends_with('>') {
        return attrs;
    }

    let mut i = 1usize;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/'
    {
        i += 1;
    }

    while i < bytes.len() {
        let ws_start = i;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'>' || bytes[i] == b'/' {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let name = &tag[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            break;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let quote = bytes[i];
        if quote != b'"' && quote != b'\'' {
            break;
        }
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        let val_end = i;
        if i < bytes.len() {
            i += 1;
        }
        let attr_end = i;
        attrs.push(ScannedAttr {
            name,
            ws_start,
            val_start,
            val_end,
            attr_end,
        });
    }

    attrs
}

fn non_empty_opt(s: String) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn collect_element_texts(xml: &str) -> Result<Vec<(String, String)>, ReviewError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<(String, String)> = Vec::new();
    let mut out = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                stack.push((name, String::new()));
            }
            Ok(Event::Text(ref e)) => {
                if let Some((_, buf)) = stack.last_mut() {
                    if let Ok(t) = e.unescape() {
                        buf.push_str(&t);
                    }
                }
            }
            Ok(Event::End(_)) => {
                if let Some((name, text)) = stack.pop() {
                    out.push((name, text));
                }
            }
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    Ok(out)
}

/// Inspects `docProps/core.xml` and `docProps/app.xml` and returns structured metadata fields.
pub fn inspect_metadata(
    core_xml: Option<&str>,
    app_xml: Option<&str>,
) -> Result<MetadataReport, ReviewError> {
    let mut rep = MetadataReport::default();

    if let Some(core) = core_xml {
        for (name, text) in collect_element_texts(core)? {
            let local = name.rsplit(':').next().unwrap_or(&name);
            let val = non_empty_opt(text);
            match local {
                "creator" => rep.creator = val,
                "lastModifiedBy" => rep.last_modified_by = val,
                "title" => rep.title = val,
                "subject" => rep.subject = val,
                "description" => rep.description = val,
                "keywords" => rep.keywords = val,
                "category" => rep.category = val,
                "contentStatus" => rep.content_status = val,
                "revision" => rep.revision = val,
                "created" => rep.created = val,
                "modified" => rep.modified = val,
                _ => {}
            }
        }
    }

    if let Some(app) = app_xml {
        for (name, text) in collect_element_texts(app)? {
            let local = name.rsplit(':').next().unwrap_or(&name);
            let val = non_empty_opt(text);
            match local {
                "Company" => rep.company = val,
                "Manager" => rep.manager = val,
                "Template" => rep.template = val,
                "Application" => rep.application = val,
                "HyperlinkBase" => rep.hyperlink_base = val,
                _ => {}
            }
        }
    }

    rep.has_identifying_metadata = [
        &rep.creator,
        &rep.last_modified_by,
        &rep.title,
        &rep.subject,
        &rep.description,
        &rep.keywords,
        &rep.category,
        &rep.content_status,
        &rep.company,
        &rep.manager,
        &rep.hyperlink_base,
    ]
    .iter()
    .any(|v| v.is_some());

    Ok(rep)
}

fn clear_xml_elements_by_local_name(
    xml: &str,
    target_locals: &[&str],
) -> Result<(String, Vec<String>), ReviewError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut patches = PatchSet::new();
    let mut cleared = Vec::new();
    let mut active_target: Option<(String, usize, usize)> = None; // (local_name, depth, inner_start)
    let mut depth = 0usize;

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
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let local = name.rsplit(':').next().unwrap_or(&name).to_string();
                if active_target.is_none() && target_locals.contains(&local.as_str()) {
                    active_target = Some((local, depth, ev_end));
                }
            }
            Event::End(_) => {
                if let Some((local, target_depth, inner_start)) = active_target.take() {
                    if depth == target_depth {
                        if inner_start < ev_start {
                            patches.replace(
                                ByteSpan {
                                    start: inner_start,
                                    end: ev_start,
                                },
                                "",
                            );
                            cleared.push(local);
                        }
                    } else {
                        active_target = Some((local, target_depth, inner_start));
                    }
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        return Ok((xml.to_string(), cleared));
    }
    let updated = patches.apply(xml)?;
    Ok((updated, cleared))
}

/// Clears personal/identifying properties in `docProps/core.xml` (`creator`,
/// `lastModifiedBy`, `keywords`, `title`, `subject`, `description`, `category`,
/// `contentStatus`, `lastPrinted`) using surgical byte-span patches.
pub fn sanitize_core_xml(core_xml: &str) -> Result<(String, Vec<String>), ReviewError> {
    const CORE_FIELDS: &[&str] = &[
        "creator",
        "lastModifiedBy",
        "title",
        "subject",
        "description",
        "keywords",
        "category",
        "contentStatus",
        "lastPrinted",
    ];
    clear_xml_elements_by_local_name(core_xml, CORE_FIELDS)
}

/// Clears identifying application properties in `docProps/app.xml` (`Company`,
/// `Manager`, `Template`, `HyperlinkBase`) using surgical byte-span patches.
pub fn sanitize_app_xml(app_xml: &str) -> Result<(String, Vec<String>), ReviewError> {
    const APP_FIELDS: &[&str] = &["Company", "Manager", "Template", "HyperlinkBase"];
    clear_xml_elements_by_local_name(app_xml, APP_FIELDS)
}

fn derive_initials(author: &str) -> String {
    let mut initials = String::new();
    for word in author.split_whitespace() {
        if let Some(ch) = word.chars().next() {
            for up in ch.to_uppercase() {
                initials.push(up);
            }
        }
    }
    initials
}

/// Replaces `w:author="..."` (and `w15:author="..."`) with `replacement` and
/// updates `w:initials="..."` across Track Changes / comments / people XML parts
/// using `PatchSet`.
pub fn anonymize_authors_in_xml(
    xml: &str,
    replacement: &str,
) -> Result<(String, usize), ReviewError> {
    let escaped_author = escape_xml_attr(replacement);
    let escaped_initials = escape_xml_attr(&derive_initials(replacement));

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut count = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(_) | Event::Empty(_) => {
                let tag = &xml[ev_start..ev_end];
                if !tag.contains("author") && !tag.contains("initials") {
                    continue;
                }
                for attr in scan_tag_attributes(tag) {
                    if attr.name == "w:author" || attr.name == "w15:author" {
                        patches.replace(
                            ByteSpan {
                                start: ev_start + attr.val_start,
                                end: ev_start + attr.val_end,
                            },
                            escaped_author.clone(),
                        );
                        count += 1;
                    } else if attr.name == "w:initials" {
                        patches.replace(
                            ByteSpan {
                                start: ev_start + attr.val_start,
                                end: ev_start + attr.val_end,
                            },
                            escaped_initials.clone(),
                        );
                        count += 1;
                    }
                }
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        return Ok((xml.to_string(), 0));
    }
    let updated = patches.apply(xml)?;
    Ok((updated, count))
}

/// Strips all `w:rsid*` attributes (`w:rsidR`, `w:rsidRDefault`, `w:rsidP`,
/// `w:rsidRPr`, `w:rsidTr`, `w:rsidSect`, `w:rsidDel`, etc.) cleanly via `PatchSet`.
pub fn strip_rsids_in_xml(xml: &str) -> Result<(String, usize), ReviewError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut count = 0usize;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(_) | Event::Empty(_) => {
                let tag = &xml[ev_start..ev_end];
                if !tag.contains("w:rsid") {
                    continue;
                }
                for attr in scan_tag_attributes(tag) {
                    if attr.name.starts_with("w:rsid") {
                        patches.delete(ByteSpan {
                            start: ev_start + attr.ws_start,
                            end: ev_start + attr.attr_end,
                        });
                        count += 1;
                    }
                }
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        return Ok((xml.to_string(), 0));
    }
    let updated = patches.apply(xml)?;
    Ok((updated, count))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordx_span::DocumentIndex;

    const SAMPLE_CORE: &str = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">"#,
        r#"<dc:title>Confidential Draft</dc:title>"#,
        r#"<dc:creator>Alice Example</dc:creator>"#,
        r#"<cp:keywords>climate, aerosol</cp:keywords>"#,
        r#"<cp:lastModifiedBy>Bob Example</cp:lastModifiedBy>"#,
        r#"<cp:revision>7</cp:revision>"#,
        r#"<dcterms:created xsi:type="dcterms:W3CDTF">2026-01-01T00:00:00Z</dcterms:created>"#,
        r#"</cp:coreProperties>"#,
    );

    const SAMPLE_APP: &str = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">"#,
        r#"<Template>InternalMemo.dotm</Template>"#,
        r#"<Application>Microsoft Macintosh Word</Application>"#,
        r#"<Company>Acme Research Lab</Company>"#,
        r#"<Manager>Dr. Boss</Manager>"#,
        r#"<Pages>12</Pages>"#,
        r#"</Properties>"#,
    );

    #[test]
    fn inspects_and_sanitizes_core_and_app_metadata() {
        let rep = inspect_metadata(Some(SAMPLE_CORE), Some(SAMPLE_APP)).unwrap();
        assert!(rep.has_identifying_metadata);
        assert_eq!(rep.creator.as_deref(), Some("Alice Example"));
        assert_eq!(rep.last_modified_by.as_deref(), Some("Bob Example"));
        assert_eq!(rep.keywords.as_deref(), Some("climate, aerosol"));
        assert_eq!(rep.company.as_deref(), Some("Acme Research Lab"));
        assert_eq!(rep.manager.as_deref(), Some("Dr. Boss"));
        assert_eq!(rep.template.as_deref(), Some("InternalMemo.dotm"));

        let (clean_core, core_cleared) = sanitize_core_xml(SAMPLE_CORE).unwrap();
        assert!(core_cleared.contains(&"creator".to_string()));
        assert!(core_cleared.contains(&"lastModifiedBy".to_string()));
        assert!(core_cleared.contains(&"keywords".to_string()));
        assert!(!clean_core.contains("Alice Example"));
        assert!(!clean_core.contains("Bob Example"));
        assert!(clean_core.contains("2026-01-01T00:00:00Z"));

        let (clean_app, app_cleared) = sanitize_app_xml(SAMPLE_APP).unwrap();
        assert_eq!(app_cleared, vec!["Template", "Company", "Manager"]);
        assert!(!clean_app.contains("Acme Research Lab"));
        assert!(!clean_app.contains("Dr. Boss"));
        assert!(!clean_app.contains("InternalMemo.dotm"));
        assert!(clean_app.contains("<Pages>12</Pages>"));

        let rep2 = inspect_metadata(Some(&clean_core), Some(&clean_app)).unwrap();
        assert!(!rep2.has_identifying_metadata);
    }

    #[test]
    fn anonymizes_authors_and_strips_rsids_preserving_text_and_root() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:body>"#,
            r#"<w:p w:rsidR="00AA1122" w:rsidRDefault="00BB3344">"#,
            r#"<w:ins w:id="1" w:author="Jane Doe" w:date="2026-10-01T00:00:00Z"><w:r w:rsidRPr="00CC5566"><w:t>Literal w:author="keep" and w:rsidR="keep"</w:t></w:r></w:ins>"#,
            r#"</w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let comments = r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:comment w:id="0" w:author="Jane Doe" w:date="2026-10-01T00:00:00Z" w:initials="JD"><w:p><w:r><w:t>Note</w:t></w:r></w:p></w:comment></w:comments>"#;

        let (anon_doc, n_doc) = anonymize_authors_in_xml(doc, "Author & Co").unwrap();
        assert_eq!(n_doc, 1);
        assert!(anon_doc.contains(r#"w:author="Author &amp; Co""#));
        assert!(anon_doc.contains(r#"Literal w:author="keep" and w:rsidR="keep""#));

        let (anon_comments, n_c) = anonymize_authors_in_xml(comments, "Reviewer One").unwrap();
        assert_eq!(n_c, 2);
        assert!(anon_comments.contains(r#"w:author="Reviewer One""#));
        assert!(anon_comments.contains(r#"w:initials="RO""#));

        let (no_rsid, r_cnt) = strip_rsids_in_xml(&anon_doc).unwrap();
        assert_eq!(r_cnt, 3);
        assert!(!no_rsid.contains(r#"w:rsidR="00AA1122""#));
        assert!(!no_rsid.contains(r#"w:rsidRDefault="00BB3344""#));
        assert!(!no_rsid.contains(r#"w:rsidRPr="00CC5566""#));
        assert!(no_rsid.contains(r#"Literal w:author="keep" and w:rsidR="keep""#));

        let idx = DocumentIndex::parse(&no_rsid).unwrap();
        assert_eq!(
            idx.paragraphs[0].final_text,
            r#"Literal w:author="keep" and w:rsidR="keep""#
        );
    }
}
