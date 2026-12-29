use std::collections::BTreeMap;

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, PatchSet, decode_attr_value, escape_xml_attr, escape_xml_text, verify_well_formed_xml,
};

use crate::ReviewError;
use crate::sanitize::{MetadataReport, inspect_metadata};

const CUSTOM_PROPS_FMTID: &str = "{D5CDD505-2E9C-101B-9397-08002B2CF9AE}";
const CORE_PROPS_NS: &str =
    "http://schemas.openxmlformats.org/package/2006/metadata/core-properties";
const DC_ELEMENTS_NS: &str = "http://purl.org/dc/elements/1.1/";
const APP_PROPS_NS: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/extended-properties";
const CUSTOM_PROPS_NS: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/custom-properties";
const VT_PROPS_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes";
const CORE_PROPS_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties";
const CORE_PROPS_CONTENT_TYPE: &str = "application/vnd.openxmlformats-package.core-properties+xml";
const APP_PROPS_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties";
const APP_PROPS_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.extended-properties+xml";
const CUSTOM_PROPS_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/custom-properties";
const CUSTOM_PROPS_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.custom-properties+xml";

const DEFAULT_CORE_XML: &str = concat!(
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
    r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" "#,
    r#"xmlns:dc="http://purl.org/dc/elements/1.1/" "#,
    r#"xmlns:dcterms="http://purl.org/dc/terms/" "#,
    r#"xmlns:dcmitype="http://purl.org/dc/dcmitype/" "#,
    r#"xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"></cp:coreProperties>"#,
);

const DEFAULT_APP_XML: &str = concat!(
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
    r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">"#,
    r#"<Application>wordx</Application></Properties>"#,
);

const DEFAULT_CUSTOM_XML: &str = concat!(
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
    r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" "#,
    r#"xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes"></Properties>"#,
);

/// Full metadata snapshot across `docProps/core.xml`, `docProps/app.xml`, and non-Zotero
/// entries in `docProps/custom.xml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetaGetReport {
    #[serde(flatten)]
    pub core_app: MetadataReport,
    pub custom: BTreeMap<String, String>,
    pub zotero_pref_count: usize,
}

/// Fields to update across `docProps/core.xml`, `docProps/app.xml`, and `docProps/custom.xml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetaSetSpec {
    pub title: Option<String>,
    pub creator: Option<String>,
    pub subject: Option<String>,
    pub description: Option<String>,
    pub keywords: Option<String>,
    pub category: Option<String>,
    pub last_modified_by: Option<String>,
    pub company: Option<String>,
    pub manager: Option<String>,
    pub custom: Vec<(String, String)>,
}

impl MetaSetSpec {
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.creator.is_none()
            && self.subject.is_none()
            && self.description.is_none()
            && self.keywords.is_none()
            && self.category.is_none()
            && self.last_modified_by.is_none()
            && self.company.is_none()
            && self.manager.is_none()
            && self.custom.is_empty()
    }
}

/// Updated XML parts and summary returned by [`apply_meta_set`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetaSetResult {
    pub updated_core_xml: Option<String>,
    pub updated_app_xml: Option<String>,
    pub updated_custom_xml: Option<String>,
    pub updated_root_rels_xml: Option<String>,
    pub updated_content_types_xml: Option<String>,
    pub core_fields_set: Vec<String>,
    pub app_fields_set: Vec<String>,
    pub custom_fields_set: Vec<String>,
    pub zotero_prefs_preserved: usize,
}

fn decode_attr(attr: &quick_xml::events::attributes::Attribute<'_>) -> String {
    decode_attr_value(attr)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_else(|_| attr.value.to_string())
}

fn is_zotero_pref_name(name: &str) -> bool {
    name == "ZOTERO_PREF" || name.starts_with("ZOTERO_PREF_")
}

/// Parses non-Zotero custom properties from `docProps/custom.xml`, returning `(map, zotero_pref_count)`.
pub fn parse_custom_properties(
    custom_xml: &str,
) -> Result<(BTreeMap<String, String>, usize), ReviewError> {
    let mut reader = Reader::from_str(custom_xml);
    reader.config_mut().trim_text(false);

    let mut custom = BTreeMap::new();
    let mut zotero_pref_count = 0usize;
    let mut active: Option<(String, bool, String)> = None; // (name, is_zotero, text_buf)
    let mut prop_depth = 0usize;
    let mut val_depth = 0usize;

    loop {
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?
        {
            Event::Eof => break,
            Event::Start(ref e) => {
                if e.local_name().as_ref() == "property" {
                    prop_depth += 1;
                    if prop_depth == 1 {
                        let name = e
                            .attributes()
                            .flatten()
                            .find(|a| a.key.as_ref() == "name")
                            .map(|a| decode_attr(&a))
                            .unwrap_or_default();
                        let is_zot = is_zotero_pref_name(name.trim());
                        if is_zot {
                            zotero_pref_count += 1;
                        }
                        active = Some((name, is_zot, String::new()));
                        val_depth = 0;
                    } else if prop_depth > 1 {
                        val_depth += 1;
                    }
                } else if prop_depth == 1 {
                    val_depth += 1;
                }
            }
            Event::Empty(ref e) => {
                if e.local_name().as_ref() == "property" && prop_depth == 0 {
                    let name = e
                        .attributes()
                        .flatten()
                        .find(|a| a.key.as_ref() == "name")
                        .map(|a| decode_attr(&a))
                        .unwrap_or_default();
                    if is_zotero_pref_name(name.trim()) {
                        zotero_pref_count += 1;
                    } else if !name.is_empty() {
                        custom.insert(name, String::new());
                    }
                }
            }
            Event::Text(ref e) => {
                if val_depth > 0
                    && let Some((_, is_zot, ref mut buf)) = active
                    && !is_zot
                {
                    buf.push_str(&e.xml10_content());
                }
            }
            Event::CData(ref e) => {
                if val_depth > 0
                    && let Some((_, is_zot, ref mut buf)) = active
                    && !is_zot
                {
                    buf.push_str(e.as_ref());
                }
            }
            Event::GeneralRef(ref e) => {
                if val_depth > 0
                    && let Some((_, is_zot, ref mut buf)) = active
                    && !is_zot
                    && let Ok(t) = wordx_span::decode_general_ref(e)
                {
                    buf.push_str(&t);
                }
            }
            Event::End(ref e) => {
                if e.local_name().as_ref() == "property" {
                    if prop_depth == 1 {
                        if let Some((name, is_zot, buf)) = active.take()
                            && !is_zot
                            && !name.is_empty()
                        {
                            custom.insert(name, buf);
                        }
                        val_depth = 0;
                    } else if prop_depth > 1 {
                        val_depth = val_depth.saturating_sub(1);
                    }
                    prop_depth = prop_depth.saturating_sub(1);
                } else if prop_depth == 1 {
                    val_depth = val_depth.saturating_sub(1);
                }
            }
            _ => {}
        }
    }

    Ok((custom, zotero_pref_count))
}

/// Inspects `docProps/core.xml`, `docProps/app.xml`, and non-Zotero properties in
/// `docProps/custom.xml` without mutating any XML.
pub fn inspect_full_metadata(
    core_xml: Option<&str>,
    app_xml: Option<&str>,
    custom_xml: Option<&str>,
) -> Result<MetaGetReport, ReviewError> {
    let core_app = inspect_metadata(core_xml, app_xml)?;
    let (custom, zotero_pref_count) = match custom_xml {
        Some(xml) => parse_custom_properties(xml)?,
        None => (BTreeMap::new(), 0),
    };
    Ok(MetaGetReport {
        core_app,
        custom,
        zotero_pref_count,
    })
}

struct RootNsInfo {
    root_qname: String,
    default_ns: Option<String>,
    prefixes: BTreeMap<String, String>, // ns_uri -> prefix ("" for default, "dc" for xmlns:dc)
}

impl RootNsInfo {
    fn prefix_for(&self, uri: &str) -> Option<String> {
        if let Some(p) = self.prefixes.get(uri) {
            return Some(if p.is_empty() {
                String::new()
            } else {
                format!("{p}:")
            });
        }
        if self.default_ns.as_deref() == Some(uri) {
            return Some(String::new());
        }
        None
    }
}

fn inspect_root_ns(xml: &str) -> Result<RootNsInfo, ReviewError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    loop {
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?
        {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let root_qname = e.name().as_ref().to_string();
                let mut default_ns = None;
                let mut prefixes = BTreeMap::new();
                for attr in e.attributes().flatten() {
                    let k = attr.key.as_ref();
                    let val = decode_attr(&attr);
                    if k == "xmlns" {
                        default_ns = Some(val);
                    } else if let Some(p) = k.strip_prefix("xmlns:") {
                        prefixes.insert(val, p.to_string());
                    }
                }
                return Ok(RootNsInfo {
                    root_qname,
                    default_ns,
                    prefixes,
                });
            }
            _ => {}
        }
    }
    Err(ReviewError::Xml("missing root XML element".to_string()))
}

fn upsert_flat_xml_elements(
    xml: &str,
    expected_root_local: &str,
    fields: &[(&str, String, &str)], // (local_name, tag_qname, new_value)
    extra_xmlns: &str,
) -> Result<(String, Vec<String>), ReviewError> {
    if fields.is_empty() {
        return Ok((xml.to_string(), Vec::new()));
    }

    struct FoundElem {
        inner_or_empty_span: ByteSpan,
        is_empty: bool,
        tag_qname: String,
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut found: BTreeMap<String, FoundElem> = BTreeMap::new();
    let mut depth = 0usize;
    let mut active: Option<(String, String, usize)> = None; // (local, qname, inner_start)
    let mut root_qname: Option<String> = None;
    let mut root_open_end: Option<usize> = None;
    let mut root_close_pos: Option<usize> = None;
    let mut root_empty_span: Option<ByteSpan> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if depth == 0 {
                    root_qname = Some(e.name().as_ref().to_string());
                    root_open_end = Some(ev_end);
                }
                depth += 1;
                if depth == 2 {
                    let local_bytes = e.local_name();
                    if let Some((local_name, _, _)) = fields
                        .iter()
                        .find(|(loc, _, _)| *loc == local_bytes.as_ref())
                    {
                        let qn = e.name().as_ref().to_string();
                        active = Some(((*local_name).to_string(), qn, ev_end));
                    }
                }
            }
            Event::Empty(ref e) => {
                if depth == 0 {
                    root_qname = Some(e.name().as_ref().to_string());
                    root_empty_span = Some(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                } else if depth == 1 {
                    let local_bytes = e.local_name();
                    if let Some((local_name, _, _)) = fields
                        .iter()
                        .find(|(loc, _, _)| *loc == local_bytes.as_ref())
                    {
                        found.entry((*local_name).to_string()).or_insert(FoundElem {
                            inner_or_empty_span: ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                            is_empty: true,
                            tag_qname: e.name().as_ref().to_string(),
                        });
                    }
                }
            }
            Event::End(_) => {
                if depth == 2 {
                    if let Some((local, qn, inner_start)) = active.take() {
                        found.entry(local).or_insert(FoundElem {
                            inner_or_empty_span: ByteSpan {
                                start: inner_start,
                                end: ev_start,
                            },
                            is_empty: false,
                            tag_qname: qn,
                        });
                    }
                } else if depth == 1 {
                    root_close_pos = Some(ev_start);
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    let mut patches = PatchSet::new();
    let mut appended = String::new();
    let mut set_names = Vec::new();
    let mut appended_any = false;

    for (local, qname, val) in fields {
        let escaped = escape_xml_text(val);
        if let Some(elem) = found.get(*local) {
            if elem.is_empty {
                patches.replace(
                    elem.inner_or_empty_span,
                    format!("<{}>{escaped}</{}>", elem.tag_qname, elem.tag_qname),
                );
            } else {
                patches.replace(elem.inner_or_empty_span, escaped);
            }
        } else {
            appended.push_str(&format!("<{qname}>{escaped}</{qname}>"));
            appended_any = true;
        }
        set_names.push((*local).to_string());
    }

    let effective_root_qname = root_qname.as_deref().unwrap_or(expected_root_local);
    if appended_any || !extra_xmlns.is_empty() {
        if let Some(empty_sp) = root_empty_span {
            let tag = empty_sp.slice(xml);
            let open = tag.trim_end_matches("/>").trim_end();
            patches.replace(
                empty_sp,
                format!("{open}{extra_xmlns}>{appended}</{effective_root_qname}>"),
            );
        } else if let Some(pos) = root_close_pos {
            if !extra_xmlns.is_empty()
                && let Some(open_end) = root_open_end
            {
                patches.insert_at(open_end.saturating_sub(1), extra_xmlns.to_string());
            }
            if !appended.is_empty() {
                patches.insert_at(pos, appended);
            }
        } else {
            return Err(ReviewError::Xml(format!(
                "missing closing '</{effective_root_qname}>' tag"
            )));
        }
    }

    let updated = patches.apply(xml)?;
    verify_well_formed_xml(&updated)?;
    Ok((updated, set_names))
}

fn upsert_custom_xml(
    custom_xml: &str,
    entries: &[(String, String)],
) -> Result<(String, Vec<String>, usize), ReviewError> {
    struct ExistingProp {
        inner_span: Option<ByteSpan>,
        full_empty_span: Option<ByteSpan>,
        open_tag: String,
    }

    let root_ns = inspect_root_ns(custom_xml)?;
    let prop_prefix = root_ns.prefix_for(CUSTOM_PROPS_NS).unwrap_or_else(|| {
        root_ns
            .root_qname
            .split_once(':')
            .map(|(p, _)| format!("{p}:"))
            .unwrap_or_default()
    });
    let (vt_prefix, extra_vt_xmlns) = match root_ns.prefix_for(VT_PROPS_NS) {
        Some(p) => (p, String::new()),
        None => ("vt:".to_string(), format!(r#" xmlns:vt="{VT_PROPS_NS}""#)),
    };

    let mut reader = Reader::from_str(custom_xml);
    reader.config_mut().trim_text(false);

    let mut existing: BTreeMap<String, ExistingProp> = BTreeMap::new();
    let mut max_pid = 1i64;
    let mut zotero_prefs_preserved = 0usize;
    let mut depth = 0usize;
    let mut active: Option<(String, String, usize)> = None; // (name, open_tag, inner_start)
    let mut root_open_end: Option<usize> = None;
    let mut root_close_pos: Option<usize> = None;
    let mut root_empty_span: Option<ByteSpan> = None;
    let mut root_qname: Option<String> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if depth == 0 {
                    root_qname = Some(e.name().as_ref().to_string());
                    root_open_end = Some(ev_end);
                }
                depth += 1;
                if depth == 2 && e.local_name().as_ref() == "property" {
                    let mut name = String::new();
                    for attr in e.attributes().flatten() {
                        match attr.key.as_ref() {
                            "name" => name = decode_attr(&attr),
                            "pid" => {
                                if let Ok(v) = decode_attr(&attr).trim().parse::<i64>() {
                                    max_pid = max_pid.max(v);
                                }
                            }
                            _ => {}
                        }
                    }
                    if is_zotero_pref_name(name.trim()) {
                        zotero_prefs_preserved += 1;
                    } else if !name.is_empty() {
                        active = Some((name, custom_xml[ev_start..ev_end].to_string(), ev_end));
                    }
                }
            }
            Event::Empty(ref e) => {
                if depth == 0 {
                    root_qname = Some(e.name().as_ref().to_string());
                    root_empty_span = Some(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                } else if depth == 1 && e.local_name().as_ref() == "property" {
                    let mut name = String::new();
                    for attr in e.attributes().flatten() {
                        match attr.key.as_ref() {
                            "name" => name = decode_attr(&attr),
                            "pid" => {
                                if let Ok(v) = decode_attr(&attr).trim().parse::<i64>() {
                                    max_pid = max_pid.max(v);
                                }
                            }
                            _ => {}
                        }
                    }
                    if is_zotero_pref_name(name.trim()) {
                        zotero_prefs_preserved += 1;
                    } else if !name.is_empty() {
                        let open = format!(
                            "{}>",
                            custom_xml[ev_start..ev_end]
                                .trim_end_matches("/>")
                                .trim_end()
                        );
                        existing.insert(
                            name,
                            ExistingProp {
                                inner_span: None,
                                full_empty_span: Some(ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                }),
                                open_tag: open,
                            },
                        );
                    }
                }
            }
            Event::End(_) => {
                if depth == 2 {
                    if let Some((name, open_tag, inner_start)) = active.take() {
                        existing.insert(
                            name,
                            ExistingProp {
                                inner_span: Some(ByteSpan {
                                    start: inner_start,
                                    end: ev_start,
                                }),
                                full_empty_span: None,
                                open_tag,
                            },
                        );
                    }
                } else if depth == 1 {
                    root_close_pos = Some(ev_start);
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    let mut patches = PatchSet::new();
    let mut appended = String::new();
    let mut updated_names = Vec::new();
    let mut next_pid = max_pid + 1;

    // Deduplicate keys preserving last specified value for the same key.
    let mut ordered: Vec<(&str, &str)> = Vec::new();
    for (k, v) in entries {
        let trimmed_k = k.trim();
        if let Some(pos) = ordered.iter().position(|(ek, _)| *ek == trimmed_k) {
            ordered[pos].1 = v.as_str();
        } else {
            ordered.push((trimmed_k, v.as_str()));
        }
    }

    let prop_tag = format!("{prop_prefix}property");
    let vt_tag = format!("{vt_prefix}lpwstr");
    for (k, v) in ordered {
        let val_xml = format!("<{vt_tag}>{}</{vt_tag}>", escape_xml_text(v));
        if let Some(prop) = existing.get(k) {
            if let Some(inner) = prop.inner_span {
                patches.replace(inner, val_xml);
            } else if let Some(empty_sp) = prop.full_empty_span {
                patches.replace(empty_sp, format!("{}{val_xml}</{prop_tag}>", prop.open_tag));
            }
        } else {
            let pid = next_pid;
            next_pid += 1;
            appended.push_str(&format!(
                r#"<{prop_tag} fmtid="{CUSTOM_PROPS_FMTID}" pid="{pid}" name="{}">{val_xml}</{prop_tag}>"#,
                escape_xml_attr(k)
            ));
        }
        updated_names.push(k.to_string());
    }

    let effective_root_qname = root_qname.as_deref().unwrap_or("Properties");
    if !appended.is_empty() || !extra_vt_xmlns.is_empty() {
        if let Some(empty_sp) = root_empty_span {
            let tag = empty_sp.slice(custom_xml);
            let open = tag.trim_end_matches("/>").trim_end();
            patches.replace(
                empty_sp,
                format!("{open}{extra_vt_xmlns}>{appended}</{effective_root_qname}>"),
            );
        } else if let Some(pos) = root_close_pos {
            if !extra_vt_xmlns.is_empty()
                && let Some(open_end) = root_open_end
            {
                patches.insert_at(open_end.saturating_sub(1), extra_vt_xmlns);
            }
            if !appended.is_empty() {
                patches.insert_at(pos, appended);
            }
        } else {
            return Err(ReviewError::Xml(format!(
                "missing closing '</{effective_root_qname}>' tag in docProps/custom.xml"
            )));
        }
    }

    let updated = patches.apply(custom_xml)?;
    verify_well_formed_xml(&updated)?;
    Ok((updated, updated_names, zotero_prefs_preserved))
}

pub(crate) fn ensure_override_in_ct(
    ct_xml: &str,
    part_name: &str,
    content_type: &str,
) -> Result<(String, bool), ReviewError> {
    let mut reader = Reader::from_str(ct_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut root_qname = String::from("Types");
    let mut root_close_pos: Option<usize> = None;
    let mut root_empty_span: Option<ByteSpan> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if depth == 0 && e.local_name().as_ref() == "Types" {
                    root_qname = e.name().as_ref().to_string();
                } else if e.local_name().as_ref() == "Override" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "PartName" && decode_attr(&attr) == part_name {
                            return Ok((ct_xml.to_string(), false));
                        }
                    }
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                if depth == 0 && e.local_name().as_ref() == "Types" {
                    root_qname = e.name().as_ref().to_string();
                    root_empty_span = Some(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                } else if e.local_name().as_ref() == "Override" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "PartName" && decode_attr(&attr) == part_name {
                            return Ok((ct_xml.to_string(), false));
                        }
                    }
                }
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                if depth == 0 && e.local_name().as_ref() == "Types" {
                    root_close_pos = Some(ev_start);
                }
            }
            _ => {}
        }
    }

    let child_prefix = root_qname
        .split_once(':')
        .map(|(p, _)| format!("{p}:"))
        .unwrap_or_default();
    let tag = format!(
        r#"<{child_prefix}Override PartName="{}" ContentType="{}"/>"#,
        escape_xml_attr(part_name),
        escape_xml_attr(content_type)
    );
    let mut patches = PatchSet::new();
    if let Some(empty_sp) = root_empty_span {
        let open = empty_sp.slice(ct_xml).trim_end_matches("/>").trim_end();
        patches.replace(empty_sp, format!("{open}>{tag}</{root_qname}>"));
    } else if let Some(close_idx) = root_close_pos {
        patches.insert_at(close_idx, tag);
    } else {
        return Err(ReviewError::Xml(
            "missing </Types> in [Content_Types].xml".into(),
        ));
    }
    let out = patches.apply(ct_xml)?;
    verify_well_formed_xml(&out)?;
    Ok((out, true))
}

pub(crate) fn ensure_rel_in_rels(
    rels_xml: &str,
    rel_type: &str,
    target: &str,
) -> Result<(String, bool), ReviewError> {
    let mut reader = Reader::from_str(rels_xml);
    reader.config_mut().trim_text(false);
    let mut max_id = 0usize;
    let mut depth = 0usize;
    let mut root_qname = String::from("Relationships");
    let mut root_close_pos: Option<usize> = None;
    let mut root_empty_span: Option<ByteSpan> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let is_empty = matches!(ev, Event::Empty(_));
                if depth == 0 && e.local_name().as_ref() == "Relationships" {
                    root_qname = e.name().as_ref().to_string();
                    if is_empty {
                        root_empty_span = Some(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    }
                } else if e.local_name().as_ref() == "Relationship" {
                    let mut is_match = false;
                    for attr in e.attributes().flatten() {
                        let val = decode_attr(&attr);
                        match attr.key.as_ref() {
                            "Id" => {
                                if let Some(n) =
                                    val.strip_prefix("rId").and_then(|d| d.parse().ok())
                                {
                                    max_id = max_id.max(n);
                                }
                            }
                            "Type" if val == rel_type => {
                                is_match = true;
                            }
                            "Target"
                                if val.trim_start_matches('/')
                                    == target.trim_start_matches('/') =>
                            {
                                is_match = true;
                            }
                            _ => {}
                        }
                    }
                    if is_match {
                        return Ok((rels_xml.to_string(), false));
                    }
                }
                if !is_empty {
                    depth += 1;
                }
            }
            Event::End(ref e) => {
                depth = depth.saturating_sub(1);
                if depth == 0 && e.local_name().as_ref() == "Relationships" {
                    root_close_pos = Some(ev_start);
                }
            }
            _ => {}
        }
    }

    let child_prefix = root_qname
        .split_once(':')
        .map(|(p, _)| format!("{p}:"))
        .unwrap_or_default();
    let tag = format!(
        r#"<{child_prefix}Relationship Id="rId{}" Type="{}" Target="{}"/>"#,
        max_id + 1,
        escape_xml_attr(rel_type),
        escape_xml_attr(target)
    );
    let mut patches = PatchSet::new();
    if let Some(empty_sp) = root_empty_span {
        let open = empty_sp.slice(rels_xml).trim_end_matches("/>").trim_end();
        patches.replace(empty_sp, format!("{open}>{tag}</{root_qname}>"));
    } else if let Some(close_idx) = root_close_pos {
        patches.insert_at(close_idx, tag);
    } else {
        return Err(ReviewError::Xml("missing </Relationships>".into()));
    }
    let out = patches.apply(rels_xml)?;
    verify_well_formed_xml(&out)?;
    Ok((out, true))
}

/// Updates `docProps/core.xml`, `docProps/app.xml`, and non-Zotero `docProps/custom.xml`
/// entries, creating missing parts and updating `_rels/.rels` + `[Content_Types].xml`
/// while preserving any `ZOTERO_PREF_*` entries verbatim.
pub fn apply_meta_set(
    core_xml: Option<&str>,
    app_xml: Option<&str>,
    custom_xml: Option<&str>,
    root_rels_xml: Option<&str>,
    ct_xml: Option<&str>,
    spec: &MetaSetSpec,
) -> Result<MetaSetResult, ReviewError> {
    if spec.is_empty() {
        return Err(ReviewError::Edit(
            "meta set requires at least one property flag (--title, --creator, --company, --custom, etc.)"
                .to_string(),
        ));
    }

    for (k, _) in &spec.custom {
        let trimmed = k.trim();
        if trimmed.is_empty() {
            return Err(ReviewError::Edit(
                "custom property name cannot be empty".to_string(),
            ));
        }
        if is_zotero_pref_name(trimmed) {
            return Err(ReviewError::Edit(format!(
                "cannot overwrite '{trimmed}' via meta set; use `wordx cite prefs-set` to manage Zotero preferences"
            )));
        }
    }

    let mut res = MetaSetResult::default();
    let mut cur_rels = root_rels_xml.map(str::to_string);
    let mut cur_ct = ct_xml.map(str::to_string);
    let mut rels_changed = false;
    let mut ct_changed = false;

    let has_core_updates = spec.title.is_some()
        || spec.creator.is_some()
        || spec.subject.is_some()
        || spec.description.is_some()
        || spec.keywords.is_some()
        || spec.category.is_some()
        || spec.last_modified_by.is_some();

    if has_core_updates {
        let base = core_xml.unwrap_or(DEFAULT_CORE_XML);
        let root_ns = inspect_root_ns(base)?;
        let cp_prefix = root_ns.prefix_for(CORE_PROPS_NS).unwrap_or_else(|| {
            root_ns
                .root_qname
                .split_once(':')
                .map(|(p, _)| format!("{p}:"))
                .unwrap_or_default()
        });
        let has_dc_updates = spec.title.is_some()
            || spec.creator.is_some()
            || spec.subject.is_some()
            || spec.description.is_some();
        let (dc_prefix, extra_dc_xmlns) = match root_ns.prefix_for(DC_ELEMENTS_NS) {
            Some(p) => (p, String::new()),
            None if has_dc_updates => (
                "dc:".to_string(),
                format!(r#" xmlns:dc="{DC_ELEMENTS_NS}""#),
            ),
            None => ("dc:".to_string(), String::new()),
        };

        let mut core_fields: Vec<(&str, String, &str)> = Vec::new();
        if let Some(ref v) = spec.title {
            core_fields.push(("title", format!("{dc_prefix}title"), v));
        }
        if let Some(ref v) = spec.creator {
            core_fields.push(("creator", format!("{dc_prefix}creator"), v));
        }
        if let Some(ref v) = spec.subject {
            core_fields.push(("subject", format!("{dc_prefix}subject"), v));
        }
        if let Some(ref v) = spec.description {
            core_fields.push(("description", format!("{dc_prefix}description"), v));
        }
        if let Some(ref v) = spec.keywords {
            core_fields.push(("keywords", format!("{cp_prefix}keywords"), v));
        }
        if let Some(ref v) = spec.category {
            core_fields.push(("category", format!("{cp_prefix}category"), v));
        }
        if let Some(ref v) = spec.last_modified_by {
            core_fields.push(("lastModifiedBy", format!("{cp_prefix}lastModifiedBy"), v));
        }

        let (updated, set_names) =
            upsert_flat_xml_elements(base, "coreProperties", &core_fields, &extra_dc_xmlns)?;
        res.updated_core_xml = Some(updated);
        res.core_fields_set = set_names;
        if core_xml.is_none() {
            if let Some(ref rels) = cur_rels {
                let (next_rels, changed) =
                    ensure_rel_in_rels(rels, CORE_PROPS_REL_TYPE, "docProps/core.xml")?;
                if changed {
                    cur_rels = Some(next_rels);
                    rels_changed = true;
                }
            }
            if let Some(ref ct) = cur_ct {
                let (next_ct, changed) =
                    ensure_override_in_ct(ct, "/docProps/core.xml", CORE_PROPS_CONTENT_TYPE)?;
                if changed {
                    cur_ct = Some(next_ct);
                    ct_changed = true;
                }
            }
        }
    }

    if spec.company.is_some() || spec.manager.is_some() {
        let base = app_xml.unwrap_or(DEFAULT_APP_XML);
        let root_ns = inspect_root_ns(base)?;
        let app_prefix = root_ns.prefix_for(APP_PROPS_NS).unwrap_or_else(|| {
            root_ns
                .root_qname
                .split_once(':')
                .map(|(p, _)| format!("{p}:"))
                .unwrap_or_default()
        });
        let mut app_fields: Vec<(&str, String, &str)> = Vec::new();
        if let Some(ref v) = spec.company {
            app_fields.push(("Company", format!("{app_prefix}Company"), v));
        }
        if let Some(ref v) = spec.manager {
            app_fields.push(("Manager", format!("{app_prefix}Manager"), v));
        }
        let (updated, set_names) = upsert_flat_xml_elements(base, "Properties", &app_fields, "")?;
        res.updated_app_xml = Some(updated);
        res.app_fields_set = set_names;
        if app_xml.is_none() {
            if let Some(ref rels) = cur_rels {
                let (next_rels, changed) =
                    ensure_rel_in_rels(rels, APP_PROPS_REL_TYPE, "docProps/app.xml")?;
                if changed {
                    cur_rels = Some(next_rels);
                    rels_changed = true;
                }
            }
            if let Some(ref ct) = cur_ct {
                let (next_ct, changed) =
                    ensure_override_in_ct(ct, "/docProps/app.xml", APP_PROPS_CONTENT_TYPE)?;
                if changed {
                    cur_ct = Some(next_ct);
                    ct_changed = true;
                }
            }
        }
    }

    if !spec.custom.is_empty() {
        let base = custom_xml.unwrap_or(DEFAULT_CUSTOM_XML);
        let (updated, set_names, preserved) = upsert_custom_xml(base, &spec.custom)?;
        res.updated_custom_xml = Some(updated);
        res.custom_fields_set = set_names;
        res.zotero_prefs_preserved = preserved;
        if custom_xml.is_none() {
            if let Some(ref rels) = cur_rels {
                let (next_rels, changed) =
                    ensure_rel_in_rels(rels, CUSTOM_PROPS_REL_TYPE, "docProps/custom.xml")?;
                if changed {
                    cur_rels = Some(next_rels);
                    rels_changed = true;
                }
            }
            if let Some(ref ct) = cur_ct {
                let (next_ct, changed) =
                    ensure_override_in_ct(ct, "/docProps/custom.xml", CUSTOM_PROPS_CONTENT_TYPE)?;
                if changed {
                    cur_ct = Some(next_ct);
                    ct_changed = true;
                }
            }
        }
    } else if let Some(cxml) = custom_xml {
        let (_, zcount) = parse_custom_properties(cxml)?;
        res.zotero_prefs_preserved = zcount;
    }

    if rels_changed {
        res.updated_root_rels_xml = cur_rels;
    }
    if ct_changed {
        res.updated_content_types_xml = cur_ct;
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_get_and_set_preserve_zotero_prefs_verbatim_and_create_missing_parts() {
        let zot_prop = r#"<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="ZOTERO_PREF_1"><vt:lpwstr>&lt;data data-version="3"&gt;&lt;style id="http://www.zotero.org/styles/nature"/&gt;&lt;/data&gt;</vt:lpwstr></property>"#;
        let custom_with_zot = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">{zot_prop}<property fmtid="{{D5CDD505-2E9C-101B-9397-08002B2CF9AE}}" pid="3" name="GrantID"><vt:lpwstr>G-001</vt:lpwstr></property></Properties>"#
        );
        let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
        let ct_xml = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;

        let spec = MetaSetSpec {
            title: Some("Adaptive Solver Benchmark".to_string()),
            creator: Some("Lead Author".to_string()),
            keywords: Some("climate, circulation".to_string()),
            company: Some("Ocean Institute".to_string()),
            custom: vec![
                ("GrantID".to_string(), "G-999".to_string()),
                ("SubmissionStage".to_string(), "Revised & Clean".to_string()),
            ],
            ..Default::default()
        };

        let res = apply_meta_set(
            None,
            None,
            Some(&custom_with_zot),
            Some(root_rels),
            Some(ct_xml),
            &spec,
        )
        .unwrap();

        let core = res.updated_core_xml.as_deref().unwrap();
        let app = res.updated_app_xml.as_deref().unwrap();
        let custom = res.updated_custom_xml.as_deref().unwrap();
        assert_eq!(res.zotero_prefs_preserved, 1);
        assert!(custom.contains(zot_prop));
        assert!(custom.contains(r#"pid="4""#));
        assert!(custom.contains("G-999"));
        assert!(custom.contains("Revised &amp; Clean"));

        let rels_out = res.updated_root_rels_xml.as_deref().unwrap();
        let ct_out = res.updated_content_types_xml.as_deref().unwrap();
        assert!(rels_out.contains("docProps/core.xml"));
        assert!(rels_out.contains("docProps/app.xml"));
        assert!(ct_out.contains("/docProps/core.xml"));
        assert!(ct_out.contains("/docProps/app.xml"));

        let got = inspect_full_metadata(Some(core), Some(app), Some(custom)).unwrap();
        assert_eq!(
            got.core_app.title.as_deref(),
            Some("Adaptive Solver Benchmark")
        );
        assert_eq!(got.core_app.creator.as_deref(), Some("Lead Author"));
        assert_eq!(
            got.core_app.keywords.as_deref(),
            Some("climate, circulation")
        );
        assert_eq!(got.core_app.company.as_deref(), Some("Ocean Institute"));
        assert_eq!(got.custom.get("GrantID").map(String::as_str), Some("G-999"));
        assert_eq!(
            got.custom.get("SubmissionStage").map(String::as_str),
            Some("Revised & Clean")
        );
        assert!(!got.custom.contains_key("ZOTERO_PREF_1"));
        assert_eq!(got.zotero_pref_count, 1);

        // Attempt to overwrite ZOTERO_PREF_1 must be rejected cleanly.
        let bad = MetaSetSpec {
            custom: vec![("ZOTERO_PREF_1".to_string(), "evil".to_string())],
            ..Default::default()
        };
        assert!(apply_meta_set(None, None, Some(custom), None, None, &bad).is_err());
    }
}
