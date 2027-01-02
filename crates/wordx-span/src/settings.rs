use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};

use crate::protect::{AgilePasswordHash, DocumentProtectionHash};
use crate::{ByteSpan, PatchSet, SpanError};

const CT_SETTINGS_ORDER: &[&str] = &[
    "mirrorMargins",
    "alignBordersAndEdges",
    "bordersDoNotSurroundHeader",
    "bordersDoNotSurroundFooter",
    "gutterAtTop",
    "hideSpellingErrors",
    "hideGrammaticalErrors",
    "activeWritingStyle",
    "proofState",
    "formsDesign",
    "attachedTemplate",
    "linkStyles",
    "stylePaneFormatFilter",
    "stylePaneSortMethod",
    "documentType",
    "mailMerge",
    "revisionView",
    "trackRevisions",
    "doNotTrackMoves",
    "doNotTrackFormatting",
    "documentProtection",
    "autoFormatOverride",
    "styleLockTheme",
    "styleLockQFSet",
    "defaultTabStop",
    "autoHyphenation",
    "consecutiveHyphenLimit",
    "hyphenationZone",
    "doNotHyphenateCaps",
    "showEnvelope",
    "summaryLength",
    "clickAndTypeStyle",
    "defaultTableStyle",
    "evenAndOddHeaders",
    "bookFoldRevPrinting",
    "bookFoldPrinting",
    "bookFoldPrintingSheets",
    "drawingGridHorizontalSpacing",
    "drawingGridVerticalSpacing",
    "displayHorizontalDrawingGridEvery",
    "displayVerticalDrawingGridEvery",
    "doNotUseMarginsForDrawingGridOrigin",
    "drawingGridHorizontalOrigin",
    "drawingGridVerticalOrigin",
    "doNotShadeFormData",
    "noPunctuationKerning",
    "characterSpacingControl",
    "printTwoOnOne",
    "strictFirstAndLastChars",
    "noLineBreaksAfter",
    "noLineBreaksBefore",
    "savePreviewPicture",
    "doNotValidateAgainstSchema",
    "saveInvalidXml",
    "ignoreMixedContent",
    "alwaysShowPlaceholderText",
    "doNotDemarcateInvalidXml",
    "saveXmlDataOnly",
    "useXSLTWhenSaving",
    "saveThroughXslt",
    "showXMLTags",
    "alwaysMergeEmptyNamespace",
    "updateFields",
    "hdrShapeDefaults",
    "footnotePr",
    "endnotePr",
    "compat",
    "docVars",
    "rsids",
    "mathPr",
    "uiCompat97To2003",
    "attachedSchema",
    "themeFontLang",
    "clrSchemeMapping",
    "doNotIncludeSubdocsInStats",
    "doNotAutoCompressPictures",
    "forceUpgrade",
    "captions",
    "readModeInkLockDown",
    "smartTagType",
    "schemaLibrary",
    "shapeDefaults",
    "doNotEmbedSmartTags",
    "compatSetting",
    "decimalSymbol",
    "listSeparator",
    "docId",
    "chartTrackingRefBased",
];

fn post_elements_after(local_name: &str) -> &'static [&'static str] {
    match CT_SETTINGS_ORDER.iter().position(|&n| n == local_name) {
        Some(idx) => &CT_SETTINGS_ORDER[idx + 1..],
        None => &[],
    }
}

/// WordprocessingML main namespace URI (`http://schemas.openxmlformats.org/wordprocessingml/2006/main`).
pub const WML_NS_URI: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const WORD_COMPAT_URI: &str = "http://schemas.microsoft.com/office/word";

/// Namespace metadata detected from the `<w:settings>` root element of `word/settings.xml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsNs {
    /// Qualified name of the root element (e.g., `"w:settings"`, `"settings"`, or `"wml:settings"`).
    pub root_qname: String,
    /// Prefix (including trailing `':'`) for child element names, or empty for the default namespace.
    pub elem_prefix: String,
    /// Prefix (including trailing `':'`) for WordprocessingML attribute names, or empty if unprefixed.
    pub attr_prefix: String,
}

/// A top-level child element match inside `<w:settings>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsElementMatch {
    /// Full byte span of the element (`<tag .../>` or `<tag ...>...</tag>`).
    pub span: ByteSpan,
    /// Qualified name of the matched element (e.g., `"w:compat"`).
    pub qname: String,
    /// Byte offset of the closing tag (`</...>`) for paired elements, or `None` for self-closing elements.
    pub close_tag_start: Option<usize>,
    /// Whether the element evaluates to truthy under OOXML `CT_OnOff` rules.
    pub truthy: bool,
}

/// Result of scanning top-level children of `<w:settings>` in `word/settings.xml` for a target element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsScan {
    /// Namespace metadata detected from the `<w:settings>` root element, if present.
    pub ns: Option<SettingsNs>,
    /// Byte span of a self-closing `<w:settings .../>` root element, if the root is self-closing.
    pub settings_empty_span: Option<ByteSpan>,
    /// Byte offset of the `</w:settings>` closing tag, if found.
    pub settings_close_pos: Option<usize>,
    /// Byte offset before the first top-level child following the target element in ECMA-376
    /// `CT_Settings` order (respecting outer `<mc:AlternateContent>` wrappers), if any.
    pub insert_pos: Option<usize>,
    /// All top-level occurrences of the target element found inside `<w:settings>` (outside `<mc:Fallback>`).
    pub matches: Vec<SettingsElementMatch>,
}

impl SettingsScan {
    /// Returns the preferred byte offset for inserting a new top-level element:
    /// before the first subsequent `CT_Settings` child if present, otherwise before `</w:settings>`.
    pub fn insert_offset(&self) -> Option<usize> {
        self.insert_pos.or(self.settings_close_pos)
    }
}

fn detect_settings_ns(e: &quick_xml::events::BytesStart<'_>) -> SettingsNs {
    let root_qname = e.name().as_ref().to_string();
    let elem_prefix = root_qname
        .split_once(':')
        .map(|(p, _)| format!("{p}:"))
        .unwrap_or_default();
    let attr_prefix = if !elem_prefix.is_empty() {
        elem_prefix.clone()
    } else {
        let mut bound_wml = None;
        for attr in e.attributes().flatten() {
            if let Some(p) = attr.key.as_ref().strip_prefix("xmlns:")
                && let Ok(v) = crate::decode_attr_value(&attr)
                && v.trim() == WML_NS_URI
            {
                bound_wml = Some(format!("{p}:"));
                break;
            }
        }
        bound_wml.unwrap_or_default()
    };
    SettingsNs {
        root_qname,
        elem_prefix,
        attr_prefix,
    }
}

fn format_setting_elem(
    ns: &SettingsNs,
    local_name: &str,
    attr_val: Option<(&str, &str)>,
) -> String {
    let ep = &ns.elem_prefix;
    let ap = &ns.attr_prefix;
    match attr_val {
        Some((k, v)) => format!(r#"<{ep}{local_name} {ap}{k}="{v}"/>"#),
        None => format!("<{ep}{local_name}/>"),
    }
}

#[inline]
fn is_mc_transparent(qname: &str) -> bool {
    matches!(qname, "mc:AlternateContent" | "mc:Choice")
}

/// Scans top-level children of `<w:settings>` in `settings_xml` for `target_local`.
///
/// Detects root namespace prefixes (`SettingsNs`), skips `<mc:Fallback>` blocks, treats
/// `<mc:AlternateContent>` and `<mc:Choice>` transparently (recording the outer
/// `<mc:AlternateContent>` start offset for ordered insertion), collects all top-level
/// occurrences of `target_local`, and computes the ECMA-376 `CT_Settings` insertion offset.
///
/// Returns `Err(SpanError::XmlParse)` if XML parsing fails or a matched top-level
/// `target_local` start tag is unclosed at EOF.
pub fn scan_settings_top_level(
    settings_xml: &str,
    target_local: &str,
) -> Result<SettingsScan, SpanError> {
    let post_elements = post_elements_after(target_local);
    let mut reader = Reader::from_str(settings_xml);
    reader.config_mut().trim_text(false);
    let mut in_settings = false;
    let mut settings_ns: Option<SettingsNs> = None;
    let mut depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut mc_depth = 0usize;
    let mut outer_ac_start: Option<usize> = None;
    let mut insert_pos: Option<usize> = None;
    let mut settings_close_pos: Option<usize> = None;
    let mut settings_empty_span: Option<ByteSpan> = None;
    let mut existing_start: Option<(usize, usize, String, bool)> = None;
    let mut matches: Vec<SettingsElementMatch> = Vec::new();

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
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if !in_settings && e.local_name().as_ref() == "settings" {
                    in_settings = true;
                    settings_ns = Some(detect_settings_ns(e));
                    depth = 0;
                    continue;
                }
                if !in_settings {
                    continue;
                }
                if is_mc_transparent(qname) {
                    if depth == 0 && mc_depth == 0 && qname == "mc:AlternateContent" {
                        outer_ac_start = Some(ev_start);
                    }
                    mc_depth += 1;
                    continue;
                }
                if depth == 0 {
                    let local = e.local_name();
                    if local.as_ref() == target_local && existing_start.is_none() {
                        existing_start =
                            Some((ev_start, depth, qname.to_string(), is_ct_on_off_truthy(e)));
                    } else if insert_pos.is_none() && post_elements.contains(&local.as_ref()) {
                        insert_pos = Some(outer_ac_start.unwrap_or(ev_start));
                    }
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if fallback_depth > 0 {
                    continue;
                }
                if !in_settings && e.local_name().as_ref() == "settings" {
                    settings_ns = Some(detect_settings_ns(e));
                    settings_empty_span = Some(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                    break;
                }
                if !in_settings || is_mc_transparent(qname) {
                    continue;
                }
                if depth == 0 {
                    let local = e.local_name();
                    if local.as_ref() == target_local {
                        matches.push(SettingsElementMatch {
                            span: ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                            qname: qname.to_string(),
                            close_tag_start: None,
                            truthy: is_ct_on_off_truthy(e),
                        });
                    } else if insert_pos.is_none() && post_elements.contains(&local.as_ref()) {
                        insert_pos = Some(outer_ac_start.unwrap_or(ev_start));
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
                if fallback_depth > 0 || !in_settings {
                    continue;
                }
                if is_mc_transparent(qname) {
                    mc_depth = mc_depth.saturating_sub(1);
                    if mc_depth == 0 {
                        outer_ac_start = None;
                    }
                    continue;
                }
                if depth == 0 && e.local_name().as_ref() == "settings" {
                    settings_close_pos = Some(ev_start);
                    break;
                }
                depth = depth.saturating_sub(1);
                if let Some((start, open_depth, elem_qname, truthy)) = existing_start.take() {
                    if depth == open_depth && e.local_name().as_ref() == target_local {
                        matches.push(SettingsElementMatch {
                            span: ByteSpan { start, end: ev_end },
                            qname: elem_qname,
                            close_tag_start: Some(ev_start),
                            truthy,
                        });
                    } else {
                        existing_start = Some((start, open_depth, elem_qname, truthy));
                    }
                }
            }
            _ => {}
        }
    }

    if let Some((start, _, _, _)) = existing_start {
        return Err(SpanError::XmlParse {
            offset: start,
            detail: format!("unclosed <w:{target_local}> element"),
        });
    }

    Ok(SettingsScan {
        ns: settings_ns,
        settings_empty_span,
        settings_close_pos,
        insert_pos,
        matches,
    })
}

fn expand_self_closing_element(
    xml: &str,
    span: ByteSpan,
    qname: &str,
    inner_xml: &str,
    label: &str,
) -> Result<String, SpanError> {
    let tag = span.slice(xml);
    let open_prefix = tag
        .strip_suffix("/>")
        .ok_or_else(|| SpanError::XmlParse {
            offset: span.start,
            detail: format!("malformed self-closing <w:{label}/> element"),
        })?
        .trim_end();
    Ok(format!("{open_prefix}>{inner_xml}</{qname}>"))
}

/// Expands a self-closing `<w:settings .../>` root element into a paired open/close element
/// wrapping `inner_xml`.
pub fn expand_self_closing_settings_root(
    settings_xml: &str,
    empty_root_span: ByteSpan,
    ns: &SettingsNs,
    inner_xml: &str,
) -> Result<String, SpanError> {
    expand_self_closing_element(
        settings_xml,
        empty_root_span,
        &ns.root_qname,
        inner_xml,
        "settings",
    )
}

/// Parses `<w:compatSetting w:name="compatibilityMode" w:val="..."/>` from `word/settings.xml`.
pub fn parse_compatibility_mode(settings_xml: &str) -> Option<u32> {
    if !settings_xml.contains("compatSetting") {
        return None;
    }
    let mut reader = Reader::from_str(settings_xml);
    reader.config_mut().trim_text(false);
    let mut in_settings = false;
    let mut depth = 0usize;
    let mut in_compat = false;
    let mut compat_depth = 0usize;
    let mut fallback_depth = 0usize;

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
                if !in_settings && e.local_name().as_ref() == "settings" {
                    in_settings = true;
                    depth = 0;
                    continue;
                }
                if !in_settings || is_mc_transparent(qname) {
                    continue;
                }
                if depth == 0 && e.local_name().as_ref() == "compat" {
                    in_compat = true;
                    compat_depth = 1;
                } else if in_compat {
                    if e.local_name().as_ref() == "compatSetting"
                        && let Some(mode) = extract_compat_mode_from_attrs(e)
                    {
                        return Some(mode);
                    }
                    compat_depth += 1;
                }
                depth += 1;
            }
            Ok(Event::Empty(ref e)) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if fallback_depth > 0 || !in_settings || is_mc_transparent(qname) {
                    continue;
                }
                if in_compat
                    && e.local_name().as_ref() == "compatSetting"
                    && let Some(mode) = extract_compat_mode_from_attrs(e)
                {
                    return Some(mode);
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 || !in_settings || is_mc_transparent(qname) {
                    continue;
                }
                if in_compat {
                    compat_depth = compat_depth.saturating_sub(1);
                    if compat_depth == 0 {
                        in_compat = false;
                    }
                }
                if depth == 0 && e.local_name().as_ref() == "settings" {
                    break;
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    None
}

fn extract_compat_mode_from_attrs(e: &quick_xml::events::BytesStart<'_>) -> Option<u32> {
    let mut is_compat_mode = false;
    let mut val_num: Option<u32> = None;
    for attr in e.attributes().flatten() {
        let local = attr.key.local_name();
        let Ok(val) = crate::decode_attr_value(&attr) else {
            continue;
        };
        match local.as_ref() {
            "name" if val.trim() == "compatibilityMode" => {
                is_compat_mode = true;
            }
            "val" => {
                val_num = val.trim().parse::<u32>().ok();
            }
            _ => {}
        }
    }
    if is_compat_mode { val_num } else { None }
}

/// Surgically upgrades (or inserts) `<w:compatSetting w:name="compatibilityMode" ... w:val="{target_mode}"/>`
/// in `word/settings.xml`, creating a minimal valid `word/settings.xml` when `settings_xml` is `None`.
///
/// Returns `(updated_xml, previous_mode, changed)`.
pub fn upgrade_compatibility_mode_in_settings(
    settings_xml: Option<&str>,
    target_mode: u32,
) -> Result<(String, Option<u32>, bool), SpanError> {
    let Some(xml) = settings_xml else {
        let created = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="{WML_NS_URI}"><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="{WORD_COMPAT_URI}" w:val="{target_mode}"/></w:compat></w:settings>"#
        );
        return Ok((created, None, true));
    };

    let previous_mode = parse_compatibility_mode(xml);
    if previous_mode == Some(target_mode) {
        return Ok((xml.to_string(), previous_mode, false));
    }

    let scan = scan_settings_top_level(xml, "compat")?;
    let Some(ns) = scan.ns.as_ref() else {
        return Err(SpanError::XmlParse {
            offset: 0,
            detail: "missing <w:settings> root element in word/settings.xml".to_string(),
        });
    };

    let ep = &ns.elem_prefix;
    let ap = &ns.attr_prefix;
    let compat_setting_xml = format!(
        r#"<{ep}compatSetting {ap}name="compatibilityMode" {ap}uri="{WORD_COMPAT_URI}" {ap}val="{target_mode}"/>"#
    );

    let mut compat_setting_span: Option<ByteSpan> = None;
    let mut compat_close_pos: Option<usize> = None;
    let mut compat_empty: Option<&SettingsElementMatch> = None;
    for m in &scan.matches {
        if let Some(close_pos) = m.close_tag_start {
            if compat_close_pos.is_none() {
                compat_close_pos = Some(close_pos);
            }
            if compat_setting_span.is_none() {
                compat_setting_span = find_compat_mode_setting_in_compat(xml, m.span)?;
            }
        } else if compat_empty.is_none() {
            compat_empty = Some(m);
        }
    }

    let mut patches = PatchSet::new();
    if let Some(span) = compat_setting_span {
        let patched_tag =
            patch_compat_setting_tag(&xml[span.start..span.end], target_mode, &ns.attr_prefix)?;
        patches.replace(span, patched_tag);
    } else if let Some(pos) = compat_close_pos {
        patches.insert_at(pos, compat_setting_xml);
    } else if let Some(empty_compat) = compat_empty {
        let expanded = expand_self_closing_element(
            xml,
            empty_compat.span,
            &empty_compat.qname,
            &compat_setting_xml,
            "compat",
        )?;
        patches.replace(empty_compat.span, expanded);
    } else if let Some(span) = scan.settings_empty_span {
        let expanded = expand_self_closing_settings_root(
            xml,
            span,
            ns,
            &format!("<{ep}compat>{compat_setting_xml}</{ep}compat>"),
        )?;
        patches.replace(span, expanded);
    } else if let Some(pos) = scan.insert_offset() {
        patches.insert_at(
            pos,
            format!("<{ep}compat>{compat_setting_xml}</{ep}compat>"),
        );
    } else {
        return Err(SpanError::XmlParse {
            offset: 0,
            detail: "missing </w:settings> closing tag in word/settings.xml".to_string(),
        });
    }

    let updated = patches.apply(xml)?;
    crate::verify_well_formed_xml(&updated)?;
    let changed = updated != xml;
    Ok((updated, previous_mode, changed))
}

fn find_compat_mode_setting_in_compat(
    xml: &str,
    compat_span: ByteSpan,
) -> Result<Option<ByteSpan>, SpanError> {
    let compat_xml = compat_span.slice(xml);
    let mut reader = Reader::from_str(compat_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut compat_setting_start: Option<(usize, usize)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| SpanError::XmlParse {
            offset: compat_span.start + ev_start,
            detail: e.to_string(),
        })?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 || is_mc_transparent(qname) {
                    continue;
                }
                if depth > 0
                    && e.local_name().as_ref() == "compatSetting"
                    && is_compat_mode_setting(e)
                    && compat_setting_start.is_none()
                {
                    compat_setting_start = Some((ev_start, depth));
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if fallback_depth > 0 || is_mc_transparent(qname) {
                    continue;
                }
                if depth > 0
                    && e.local_name().as_ref() == "compatSetting"
                    && is_compat_mode_setting(e)
                    && compat_setting_start.is_none()
                {
                    return Ok(Some(ByteSpan {
                        start: compat_span.start + ev_start,
                        end: compat_span.start + ev_end,
                    }));
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 || is_mc_transparent(qname) {
                    continue;
                }
                depth = depth.saturating_sub(1);
                if let Some((cs_start, cs_depth)) = compat_setting_start
                    && depth == cs_depth
                    && e.local_name().as_ref() == "compatSetting"
                {
                    return Ok(Some(ByteSpan {
                        start: compat_span.start + cs_start,
                        end: compat_span.start + ev_end,
                    }));
                }
            }
            _ => {}
        }
    }

    if let Some((cs_start, _)) = compat_setting_start {
        return Err(SpanError::XmlParse {
            offset: compat_span.start + cs_start,
            detail: "unclosed <w:compatSetting> element".to_string(),
        });
    }

    Ok(None)
}

fn is_compat_mode_setting(e: &quick_xml::events::BytesStart<'_>) -> bool {
    e.attributes().flatten().any(|attr| {
        attr.key.local_name().as_ref() == "name"
            && crate::decode_attr_value(&attr)
                .map(|v| v.trim() == "compatibilityMode")
                .unwrap_or(false)
    })
}

#[inline]
fn for_each_xml_attr<F>(tag: &str, mut f: F) -> usize
where
    F: FnMut(usize, &str, usize, usize, usize),
{
    let bytes = tag.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    if i < len && bytes[i] == b'<' {
        i += 1;
    }
    while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/' {
        i += 1;
    }

    while i < len {
        let ws_start = i;
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] == b'>' || bytes[i] == b'/' {
            return i;
        }
        let name_start = i;
        while i < len
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let attr_name = &tag[name_start..i];
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            return ws_start;
        }
        let quote = bytes[i];
        if quote != b'"' && quote != b'\'' {
            while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                i += 1;
            }
            continue;
        }
        i += 1;
        let val_start = i;
        while i < len && bytes[i] != quote {
            i += 1;
        }
        if i >= len {
            return len;
        }
        let val_end = i;
        i += 1;
        f(ws_start, attr_name, val_start, val_end, i);
    }
    len
}

fn patch_compat_setting_tag(
    tag: &str,
    target_mode: u32,
    fallback_attr_prefix: &str,
) -> Result<String, SpanError> {
    let mut val_span: Option<(usize, usize)> = None;
    let mut has_uri = false;
    let mut uri_span: Option<(usize, usize, bool)> = None;
    let mut detected_attr_prefix: Option<String> = None;

    let open_close_pos = for_each_xml_attr(
        tag,
        |_ws_start, attr_name, val_start, val_end, _attr_end| {
            let (prefix, local) = attr_name
                .rsplit_once(':')
                .map(|(p, l)| (Some(format!("{p}:")), l))
                .unwrap_or((None, attr_name));
            if detected_attr_prefix.is_none() && matches!(local, "name" | "val" | "uri") {
                detected_attr_prefix = Some(prefix.unwrap_or_default());
            }
            if local == "val" {
                val_span = Some((val_start, val_end));
            } else if local == "uri" {
                has_uri = true;
                let empty = tag[val_start..val_end].trim().is_empty();
                uri_span = Some((val_start, val_end, empty));
            }
        },
    );

    let ap = detected_attr_prefix
        .as_deref()
        .unwrap_or(fallback_attr_prefix);
    let mut patches = PatchSet::new();
    let mode_str = target_mode.to_string();
    if let Some((vs, ve)) = val_span
        && &tag[vs..ve] != mode_str
    {
        patches.replace(ByteSpan { start: vs, end: ve }, mode_str.clone());
    }
    if let Some((us, ue, is_empty)) = uri_span
        && is_empty
    {
        patches.replace(ByteSpan { start: us, end: ue }, WORD_COMPAT_URI.to_string());
    }

    let mut insert_extra = String::new();
    if !has_uri {
        insert_extra.push_str(&format!(r#" {ap}uri="{WORD_COMPAT_URI}""#));
    }
    if val_span.is_none() {
        insert_extra.push_str(&format!(r#" {ap}val="{mode_str}""#));
    }
    if !insert_extra.is_empty() {
        patches.insert_at(open_close_pos, insert_extra);
    }

    if patches.is_empty() {
        Ok(tag.to_string())
    } else {
        patches.apply(tag)
    }
}

/// Surgically ensures `<w:trackRevisions/>` is present inside `word/settings.xml`
/// in ECMA-376 `CT_Settings` sequence order.
/// Returns `Ok(None)` if already enabled, or `Ok(Some(updated_xml))` if inserted.
pub fn ensure_track_revisions(settings_xml: &str) -> Result<Option<String>, SpanError> {
    ensure_setting_element(settings_xml, "trackRevisions", None)
}

/// Surgically ensures `<w:updateFields w:val="true"/>` is present inside `word/settings.xml`
/// in ECMA-376 `CT_Settings` sequence order.
/// Returns `Ok(None)` if already present, or `Ok(Some(updated_xml))` if inserted.
pub fn ensure_update_fields(settings_xml: &str) -> Result<Option<String>, SpanError> {
    ensure_setting_element(settings_xml, "updateFields", Some(("val", "true")))
}

/// Surgically ensures `<w:evenAndOddHeaders/>` is present inside `word/settings.xml`
/// in ECMA-376 `CT_Settings` sequence order.
/// Returns `Ok(None)` if already enabled, or `Ok(Some(updated_xml))` if inserted.
pub fn ensure_even_and_odd_headers(settings_xml: &str) -> Result<Option<String>, SpanError> {
    ensure_setting_element(settings_xml, "evenAndOddHeaders", None)
}

/// Surgically ensures `<w:mirrorMargins/>` is present inside `word/settings.xml`
/// in ECMA-376 `CT_Settings` sequence order.
/// Returns `Ok(None)` if already enabled, or `Ok(Some(updated_xml))` if inserted.
pub fn ensure_mirror_margins(settings_xml: &str) -> Result<Option<String>, SpanError> {
    ensure_setting_element(settings_xml, "mirrorMargins", None)
}

/// Returns `true` if `<w:evenAndOddHeaders/>` is enabled in `word/settings.xml`,
/// ignoring XML comments and `<mc:Fallback>` blocks.
pub fn parse_even_and_odd_headers(settings_xml: Option<&str>) -> bool {
    parse_ct_on_off_setting(settings_xml, "evenAndOddHeaders")
}

/// Returns `true` if `<w:mirrorMargins/>` is enabled in `word/settings.xml`,
/// ignoring XML comments and `<mc:Fallback>` blocks.
pub fn parse_mirror_margins(settings_xml: Option<&str>) -> bool {
    parse_ct_on_off_setting(settings_xml, "mirrorMargins")
}

/// Enables (`enabled = true`) or disables (`enabled = false`) `<w:evenAndOddHeaders/>`
/// in `word/settings.xml`, respecting ECMA-376 `CT_Settings` element ordering.
///
/// When `settings_xml` is `None` and `enabled` is `true`, a minimal valid `word/settings.xml`
/// document containing `<w:evenAndOddHeaders/>` is created and returned.
/// Returns `Ok(None)` when no modification is needed.
pub fn set_even_and_odd_headers(
    settings_xml: Option<&str>,
    enabled: bool,
) -> Result<Option<String>, SpanError> {
    set_ct_on_off_setting(
        settings_xml,
        "evenAndOddHeaders",
        "<w:evenAndOddHeaders/>",
        enabled,
    )
}

/// Enables (`enabled = true`) or disables (`enabled = false`) `<w:mirrorMargins/>`
/// in `word/settings.xml`, respecting ECMA-376 `CT_Settings` element ordering.
///
/// When `settings_xml` is `None` and `enabled` is `true`, a minimal valid `word/settings.xml`
/// document containing `<w:mirrorMargins/>` is created and returned.
/// Returns `Ok(None)` when no modification is needed.
pub fn set_mirror_margins(
    settings_xml: Option<&str>,
    enabled: bool,
) -> Result<Option<String>, SpanError> {
    set_ct_on_off_setting(settings_xml, "mirrorMargins", "<w:mirrorMargins/>", enabled)
}

fn parse_ct_on_off_setting(settings_xml: Option<&str>, local_name: &str) -> bool {
    let Some(xml) = settings_xml else {
        return false;
    };
    if !xml.contains(local_name) {
        return false;
    }
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut in_settings = false;
    let mut depth = 0usize;
    let mut fallback_depth = 0usize;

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
                if !in_settings && e.local_name().as_ref() == "settings" {
                    in_settings = true;
                    depth = 0;
                } else if in_settings && !is_mc_transparent(qname) {
                    if depth == 0 && e.local_name().as_ref() == local_name {
                        return is_ct_on_off_truthy(e);
                    }
                    depth += 1;
                }
            }
            Ok(Event::Empty(ref e)) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if fallback_depth > 0 || is_mc_transparent(qname) {
                    continue;
                }
                if in_settings && depth == 0 && e.local_name().as_ref() == local_name {
                    return is_ct_on_off_truthy(e);
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 || !in_settings || is_mc_transparent(qname) {
                    continue;
                }
                if depth == 0 && e.local_name().as_ref() == "settings" {
                    break;
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    false
}

fn set_ct_on_off_setting(
    settings_xml: Option<&str>,
    local_name: &str,
    default_element_xml: &str,
    enabled: bool,
) -> Result<Option<String>, SpanError> {
    match (settings_xml, enabled) {
        (Some(xml), true) => ensure_setting_element(xml, local_name, None),
        (None, true) => {
            let created = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="{WML_NS_URI}">{default_element_xml}</w:settings>"#
            );
            Ok(Some(created))
        }
        (Some(xml), false) => remove_setting_element(xml, local_name),
        (None, false) => Ok(None),
    }
}

fn remove_setting_element(
    settings_xml: &str,
    local_name: &str,
) -> Result<Option<String>, SpanError> {
    if !settings_xml.contains(local_name) {
        return Ok(None);
    }

    let scan = scan_settings_top_level(settings_xml, local_name)?;
    if scan.matches.is_empty() {
        return Ok(None);
    }

    let mut patches = PatchSet::new();
    for m in scan.matches {
        patches.delete(m.span);
    }
    patches.apply(settings_xml).map(Some)
}

fn is_truthy_on_off_str(val: &str) -> bool {
    let v = val.trim();
    v.eq_ignore_ascii_case("true") || v == "1" || v.eq_ignore_ascii_case("on")
}

fn is_ct_on_off_truthy(e: &quick_xml::events::BytesStart<'_>) -> bool {
    for attr in e.attributes().flatten() {
        if attr.key.local_name().as_ref() == "val" {
            let v = crate::decode_attr_value(&attr)
                .map(std::borrow::Cow::into_owned)
                .unwrap_or_else(|_| attr.value.to_string());
            return is_truthy_on_off_str(&v);
        }
    }
    true
}

fn ensure_setting_element(
    settings_xml: &str,
    local_name: &str,
    attr_val: Option<(&str, &str)>,
) -> Result<Option<String>, SpanError> {
    let scan = scan_settings_top_level(settings_xml, local_name)?;
    let Some(ns) = scan.ns.as_ref() else {
        return Err(SpanError::XmlParse {
            offset: 0,
            detail: "missing <w:settings> root element in word/settings.xml".to_string(),
        });
    };

    let element_xml = format_setting_elem(ns, local_name, attr_val);
    let mut patches = PatchSet::new();

    if let Some(span) = scan.settings_empty_span {
        let expanded = expand_self_closing_settings_root(settings_xml, span, ns, &element_xml)?;
        patches.replace(span, expanded);
    } else if scan.matches.is_empty() {
        let pos = scan.insert_offset().ok_or_else(|| SpanError::XmlParse {
            offset: 0,
            detail: "missing </w:settings> closing tag in word/settings.xml".to_string(),
        })?;
        patches.insert_at(pos, element_xml);
    } else if scan.matches.iter().any(|f| f.truthy) {
        if scan.matches.iter().all(|f| f.truthy) {
            return Ok(None);
        }
        for f in scan.matches {
            if !f.truthy {
                patches.delete(f.span);
            }
        }
    } else if let Some((first, rest)) = scan.matches.split_first() {
        patches.replace(first.span, element_xml);
        for f in rest {
            patches.delete(f.span);
        }
    }

    let updated = patches.apply(settings_xml)?;
    Ok(Some(updated))
}

/// OOXML `<w:documentProtection w:edit="..."/>` editing restriction mode (`ST_DocProtect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProtectionMode {
    /// No editing restriction (`w:edit="none"`).
    #[serde(rename = "none")]
    None,
    /// Read-only protection (`w:edit="readOnly"`).
    #[serde(rename = "readOnly")]
    ReadOnly,
    /// Comments-only protection (`w:edit="comments"`).
    #[serde(rename = "comments")]
    Comments,
    /// Tracked-changes-only protection (`w:edit="trackedChanges"`).
    #[serde(rename = "trackedChanges")]
    TrackedChanges,
    /// Form-fields-only protection (`w:edit="forms"`).
    #[serde(rename = "forms")]
    Forms,
}

impl ProtectionMode {
    /// Returns the exact OOXML `ST_DocProtect` attribute value.
    pub fn as_ooxml_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ReadOnly => "readOnly",
            Self::Comments => "comments",
            Self::TrackedChanges => "trackedChanges",
            Self::Forms => "forms",
        }
    }

    /// Parses a protection mode from CLI kebab-case, snake_case, or OOXML camelCase strings.
    pub fn parse_flexible(raw: &str) -> Result<Self, String> {
        let norm = raw.trim().to_ascii_lowercase();
        match norm.as_str() {
            "none" => Ok(Self::None),
            "read-only" | "readonly" | "read_only" => Ok(Self::ReadOnly),
            "comments" => Ok(Self::Comments),
            "tracked-changes" | "trackedchanges" | "tracked_changes" => Ok(Self::TrackedChanges),
            "forms" => Ok(Self::Forms),
            _ => Err(format!(
                "invalid protection mode '{raw}' (expected read-only|comments|tracked-changes|forms)"
            )),
        }
    }
}

/// Parsed `<w:documentProtection>` status from `word/settings.xml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DocumentProtectionInfo {
    /// Whether document protection is actively enforced (`enforced && (mode != none || formatting)`).
    pub protected: bool,
    /// Editing restriction mode (`none`, `readOnly`, `comments`, `trackedChanges`, `forms`).
    pub mode: ProtectionMode,
    /// Whether `w:enforcement` is enabled (`true`/`1`/`on`).
    pub enforced: bool,
    /// Whether `w:formatting` restriction is enabled (`true`/`1`/`on`).
    pub formatting: bool,
    /// Whether a password hash (`w:hash`) is configured on `<w:documentProtection>`.
    pub password_protected: bool,
}

impl Default for DocumentProtectionInfo {
    fn default() -> Self {
        Self {
            protected: false,
            mode: ProtectionMode::None,
            enforced: false,
            formatting: false,
            password_protected: false,
        }
    }
}

/// Specification for writing `<w:documentProtection>` into `word/settings.xml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentProtectionSpec {
    /// Editing restriction mode (`readOnly`, `comments`, `trackedChanges`, `forms`, or `none`).
    pub mode: ProtectionMode,
    /// Whether to enforce formatting restrictions (`w:formatting="1"`).
    pub formatting: bool,
    /// Optional OOXML Agile password hash parameters.
    pub password_hash: Option<AgilePasswordHash>,
}

fn parse_doc_protect_attrs(
    e: &quick_xml::events::BytesStart<'_>,
) -> (DocumentProtectionInfo, DocumentProtectionHash) {
    let mut mode = ProtectionMode::None;
    let mut enforced = false;
    let mut formatting = false;
    let mut crypt_algorithm_sid: Option<u32> = None;
    let mut crypt_spin_count: Option<u32> = None;
    let mut hash_b64: Option<String> = None;
    let mut salt_b64: Option<String> = None;

    for attr in e.attributes().flatten() {
        let local = attr.key.local_name();
        let val = crate::decode_attr_lossy(&attr);
        let trimmed = val.trim();
        match local.as_ref() {
            "edit" => {
                if let Ok(parsed) = ProtectionMode::parse_flexible(trimmed) {
                    mode = parsed;
                }
            }
            "enforcement" => {
                enforced = is_truthy_on_off_str(trimmed);
            }
            "formatting" => {
                formatting = is_truthy_on_off_str(trimmed);
            }
            "cryptAlgorithmSid" => {
                crypt_algorithm_sid = trimmed.parse::<u32>().ok();
            }
            "cryptSpinCount" => {
                crypt_spin_count = trimmed.parse::<u32>().ok();
            }
            "hash" => {
                if !trimmed.is_empty() {
                    hash_b64 = Some(trimmed.to_string());
                }
            }
            "salt" => {
                if !trimmed.is_empty() {
                    salt_b64 = Some(trimmed.to_string());
                }
            }
            _ => {}
        }
    }

    let password_protected = hash_b64.is_some();
    let protected = enforced && (mode != ProtectionMode::None || formatting);
    let info = DocumentProtectionInfo {
        protected,
        mode,
        enforced,
        formatting,
        password_protected,
    };
    let hash = DocumentProtectionHash {
        crypt_algorithm_sid,
        crypt_spin_count,
        hash_b64,
        salt_b64,
    };
    (info, hash)
}

/// Parses `<w:documentProtection>` from `word/settings.xml`, ignoring XML comments and
/// `<mc:Fallback>` blocks.
pub fn parse_document_protection(settings_xml: Option<&str>) -> DocumentProtectionInfo {
    parse_document_protection_with_hash(settings_xml).0
}

/// Parses `<w:documentProtection>` from `word/settings.xml` along with any stored Agile
/// password hash attributes (for verification on `clear`), ignoring XML comments and
/// `<mc:Fallback>` blocks.
pub fn parse_document_protection_with_hash(
    settings_xml: Option<&str>,
) -> (DocumentProtectionInfo, Option<DocumentProtectionHash>) {
    let Some(xml) = settings_xml else {
        return (DocumentProtectionInfo::default(), None);
    };
    if !xml.contains("documentProtection") {
        return (DocumentProtectionInfo::default(), None);
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut in_settings = false;
    let mut depth = 0usize;
    let mut fallback_depth = 0usize;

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
                if !in_settings && e.local_name().as_ref() == "settings" {
                    in_settings = true;
                    depth = 0;
                } else if in_settings && !is_mc_transparent(qname) {
                    if depth == 0 && e.local_name().as_ref() == "documentProtection" {
                        let (info, hash) = parse_doc_protect_attrs(e);
                        return (info, Some(hash));
                    }
                    depth += 1;
                }
            }
            Ok(Event::Empty(ref e)) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if fallback_depth > 0 || is_mc_transparent(qname) {
                    continue;
                }
                if in_settings && depth == 0 && e.local_name().as_ref() == "documentProtection" {
                    let (info, hash) = parse_doc_protect_attrs(e);
                    return (info, Some(hash));
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 || !in_settings || is_mc_transparent(qname) {
                    continue;
                }
                if depth == 0 && e.local_name().as_ref() == "settings" {
                    break;
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    (DocumentProtectionInfo::default(), None)
}

fn format_document_protection_elem(ns: &SettingsNs, spec: &DocumentProtectionSpec) -> String {
    let ep = &ns.elem_prefix;
    let ap = &ns.attr_prefix;
    let edit_val = spec.mode.as_ooxml_str();
    let mut out = format!(r#"<{ep}documentProtection {ap}edit="{edit_val}""#);
    if spec.formatting {
        out.push_str(&format!(r#" {ap}formatting="1""#));
    }
    out.push_str(&format!(r#" {ap}enforcement="1""#));
    if let Some(ref pw) = spec.password_hash {
        out.push_str(&format!(
            r#" {ap}cryptProviderType="rsaAES" {ap}cryptAlgorithmClass="hash" {ap}cryptAlgorithmType="typeAny" {ap}cryptAlgorithmSid="{}" {ap}cryptSpinCount="{}" {ap}hash="{}" {ap}salt="{}""#,
            pw.crypt_algorithm_sid, pw.crypt_spin_count, pw.hash_b64, pw.salt_b64
        ));
    }
    out.push_str("/>");
    out
}

/// Surgically inserts or replaces `<w:documentProtection>` in `word/settings.xml` at the
/// ECMA-376 `CT_Settings` sequence position.
///
/// - When `settings_xml` is `None`, creates a minimal valid `word/settings.xml`.
/// - When `spec.mode == ProtectionMode::TrackedChanges`, also ensures `<w:trackRevisions/>`
///   is active in `CT_Settings` order so Microsoft Word records edits immediately on open.
pub fn set_document_protection(
    settings_xml: Option<&str>,
    spec: &DocumentProtectionSpec,
) -> Result<String, SpanError> {
    let updated = match settings_xml {
        None => {
            let ns = SettingsNs {
                root_qname: "w:settings".to_string(),
                elem_prefix: "w:".to_string(),
                attr_prefix: "w:".to_string(),
            };
            let track_xml = if spec.mode == ProtectionMode::TrackedChanges {
                "<w:trackRevisions/>"
            } else {
                ""
            };
            let prot_xml = format_document_protection_elem(&ns, spec);
            format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="{WML_NS_URI}">{track_xml}{prot_xml}</w:settings>"#
            )
        }
        Some(xml) => {
            let scan = scan_settings_top_level(xml, "documentProtection")?;
            let Some(ns) = scan.ns.as_ref() else {
                return Err(SpanError::XmlParse {
                    offset: 0,
                    detail: "missing <w:settings> root element in word/settings.xml".to_string(),
                });
            };
            let prot_xml = format_document_protection_elem(ns, spec);
            let mut patches = PatchSet::new();
            if let Some(span) = scan.settings_empty_span {
                let expanded = expand_self_closing_settings_root(xml, span, ns, &prot_xml)?;
                patches.replace(span, expanded);
            } else if let Some((first, rest)) = scan.matches.split_first() {
                patches.replace(first.span, prot_xml);
                for dup in rest {
                    patches.delete(dup.span);
                }
            } else {
                let pos = scan.insert_offset().ok_or_else(|| SpanError::XmlParse {
                    offset: 0,
                    detail: "missing </w:settings> closing tag in word/settings.xml".to_string(),
                })?;
                patches.insert_at(pos, prot_xml);
            }
            let patched = patches.apply(xml)?;
            if spec.mode == ProtectionMode::TrackedChanges {
                ensure_track_revisions(&patched)?.unwrap_or(patched)
            } else {
                patched
            }
        }
    };
    Ok(updated)
}

/// Surgically removes `<w:documentProtection>` (self-closing or paired) from `word/settings.xml`,
/// ignoring XML comments and `<mc:Fallback>` blocks. Returns `Ok(None)` if no
/// `<w:documentProtection>` element is present.
pub fn clear_document_protection(settings_xml: Option<&str>) -> Result<Option<String>, SpanError> {
    match settings_xml {
        Some(xml) => remove_setting_element(xml, "documentProtection"),
        None => Ok(None),
    }
}

/// Surgically removes `<w:updateFields .../>` (self-closing) and
/// `<w:updateFields ...>...</w:updateFields>` (paired) elements from `word/settings.xml`,
/// ignoring XML comments and `<mc:Fallback>`. Returns `Ok(None)` when no `<w:updateFields>` element exists.
pub fn remove_update_fields(settings_xml: &str) -> Result<Option<String>, SpanError> {
    remove_setting_element(settings_xml, "updateFields")
}

/// Surgically removes truthy `w:dirty="true"` / `w:dirty="1"` attributes (single or double
/// quotes, along with their leading whitespace) inside `<w:fldChar ...>` and `<w:fldSimple ...>`
/// start/empty tags. Ignores XML comments and `<w:t>` text, preserves `w:dirty="false"`,
/// and returns `Ok(None)` if no truthy `w:dirty` attribute is present.
pub fn strip_dirty_field_attrs(xml: &str) -> Result<Option<String>, SpanError> {
    if !xml.contains("dirty") {
        return Ok(None);
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().map_err(|e| SpanError::XmlParse {
            offset: ev_start,
            detail: e.to_string(),
        })?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e)
                if matches!(e.local_name().as_ref(), "fldChar" | "fldSimple") =>
            {
                let mut has_truthy_dirty = false;
                for attr_res in e.attributes() {
                    let a = attr_res.map_err(|err| SpanError::XmlParse {
                        offset: ev_start,
                        detail: err.to_string(),
                    })?;
                    if a.key.local_name().as_ref() == "dirty"
                        && !a.key.as_ref().starts_with("xmlns:")
                    {
                        let decoded =
                            crate::decode_attr_value(&a).map_err(|err| SpanError::XmlParse {
                                offset: ev_start,
                                detail: err.to_string(),
                            })?;
                        if is_truthy_on_off_str(&decoded) {
                            has_truthy_dirty = true;
                            break;
                        }
                    }
                }
                if has_truthy_dirty {
                    collect_dirty_attr_deletes(&xml[ev_start..ev_end], ev_start, &mut patches);
                }
            }
            _ => {}
        }
    }

    if patches.is_empty() {
        return Ok(None);
    }
    patches.apply(xml).map(Some)
}

fn collect_dirty_attr_deletes(tag: &str, base_offset: usize, patches: &mut PatchSet) {
    for_each_xml_attr(tag, |ws_start, attr_name, val_start, val_end, attr_end| {
        let local = attr_name
            .rsplit_once(':')
            .map(|(_, l)| l)
            .unwrap_or(attr_name);
        if local == "dirty" && !attr_name.starts_with("xmlns:") {
            let raw_val = &tag[val_start..val_end];
            let decoded =
                quick_xml::escape::unescape(raw_val).unwrap_or(std::borrow::Cow::Borrowed(raw_val));
            if is_truthy_on_off_str(&decoded) {
                patches.delete(ByteSpan {
                    start: base_offset + ws_start,
                    end: base_offset + attr_end,
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify_well_formed_xml;

    #[test]
    fn expands_self_closing_settings_root_cleanly() {
        let self_closing = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;
        let updated = ensure_track_revisions(self_closing).unwrap().unwrap();
        verify_well_formed_xml(&updated).unwrap();
        assert_eq!(
            updated,
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:trackRevisions/></w:settings>"#
        );
        assert!(ensure_track_revisions(&updated).unwrap().is_none());

        let with_space = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" />"#;
        let updated2 = ensure_update_fields(with_space).unwrap().unwrap();
        verify_well_formed_xml(&updated2).unwrap();
        assert_eq!(
            updated2,
            r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:updateFields w:val="true"/></w:settings>"#
        );
        let updated3 = ensure_track_revisions(&updated2).unwrap().unwrap();
        verify_well_formed_xml(&updated3).unwrap();
        assert!(updated3.contains("<w:trackRevisions/>"));
        assert!(updated3.contains(r#"<w:updateFields w:val="true"/>"#));
    }

    #[test]
    fn inserts_track_revisions_and_update_fields_in_ct_settings_sequence_order() {
        let base = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:zoom w:percent="100"/><w:defaultTabStop w:val="420"/><w:compat/></w:settings>"#;
        let with_uf = ensure_update_fields(base).unwrap().unwrap();
        let with_both = ensure_track_revisions(&with_uf).unwrap().unwrap();
        verify_well_formed_xml(&with_both).unwrap();
        let i_zoom = with_both.find("<w:zoom").unwrap();
        let i_tr = with_both.find("<w:trackRevisions/>").unwrap();
        let i_tab = with_both.find("<w:defaultTabStop").unwrap();
        let i_eo = ensure_even_and_odd_headers(&with_both).unwrap().unwrap();
        verify_well_formed_xml(&i_eo).unwrap();
        let pos_tr = i_eo.find("<w:trackRevisions/>").unwrap();
        let pos_tab = i_eo.find("<w:defaultTabStop").unwrap();
        let pos_eo = i_eo.find("<w:evenAndOddHeaders/>").unwrap();
        let pos_uf = i_eo.find(r#"<w:updateFields w:val="true"/>"#).unwrap();
        let pos_compat = i_eo.find("<w:compat/>").unwrap();
        assert!(i_zoom < i_tr && i_tr < i_tab);
        assert!(
            pos_tr < pos_tab && pos_tab < pos_eo && pos_eo < pos_uf && pos_uf < pos_compat,
            "{i_eo}"
        );
        assert!(ensure_even_and_odd_headers(&i_eo).unwrap().is_none());
    }

    #[test]
    fn remove_update_fields_strips_self_closing_and_paired_ignoring_comments() {
        let clean = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><!-- <w:updateFields w:val="true"/> --><w:zoom w:percent="100"/></w:settings>"#;
        assert!(remove_update_fields(clean).unwrap().is_none());

        let self_closing = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><!-- <w:updateFields w:val="true"/> --><w:updateFields w:val="true"/><w:zoom w:percent="100"/></w:settings>"#;
        let out1 = remove_update_fields(self_closing).unwrap().unwrap();
        verify_well_formed_xml(&out1).unwrap();
        assert_eq!(out1, clean);
        assert!(remove_update_fields(&out1).unwrap().is_none());

        let paired = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><!-- <w:updateFields w:val="1"/> --><w:updateFields w:val="1"></w:updateFields><w:zoom w:percent="100"/></w:settings>"#;
        let out2 = remove_update_fields(paired).unwrap().unwrap();
        verify_well_formed_xml(&out2).unwrap();
        assert_eq!(
            out2,
            r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><!-- <w:updateFields w:val="1"/> --><w:zoom w:percent="100"/></w:settings>"#
        );
        assert!(remove_update_fields(&out2).unwrap().is_none());
    }

    #[test]
    fn strip_dirty_field_attrs_strips_truthy_only_and_preserves_comments_text_and_false() {
        let clean = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="false"/></w:r><w:r><w:t>w:dirty="true"</w:t></w:r></w:p></w:body><!-- <w:fldChar w:dirty="true"/> --></w:document>"#;
        assert!(strip_dirty_field_attrs(clean).unwrap().is_none());

        let dirty = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r>"#,
            r#"<w:r><w:fldChar w:dirty='1' w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:fldChar w:dirty="false" w:fldCharType="end"/></w:r>"#,
            r#"<w:fldSimple w:instr="a > b" w:dirty="true"><w:r><w:t>w:dirty="true"</w:t></w:r></w:fldSimple>"#,
            r#"<w:fldSimple w:dirty="1"/>"#,
            r#"</w:p></w:body><!-- <w:fldChar w:dirty="true"/> --></w:document>"#,
        );
        let stripped = strip_dirty_field_attrs(dirty).unwrap().unwrap();
        verify_well_formed_xml(&stripped).unwrap();
        assert_eq!(
            stripped,
            concat!(
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
                r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
                r#"<w:r><w:fldChar w:dirty="false" w:fldCharType="end"/></w:r>"#,
                r#"<w:fldSimple w:instr="a > b"><w:r><w:t>w:dirty="true"</w:t></w:r></w:fldSimple>"#,
                r#"<w:fldSimple/>"#,
                r#"</w:p></w:body><!-- <w:fldChar w:dirty="true"/> --></w:document>"#,
            )
        );
        assert!(strip_dirty_field_attrs(&stripped).unwrap().is_none());
    }

    #[test]
    fn parses_and_upgrades_compatibility_mode_in_all_layouts() {
        let legacy_11 = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="11"/></w:compat></w:settings>"#;
        assert_eq!(parse_compatibility_mode(legacy_11), Some(11));

        let (up_11, prev_11, ch_11) =
            upgrade_compatibility_mode_in_settings(Some(legacy_11), 15).unwrap();
        verify_well_formed_xml(&up_11).unwrap();
        assert_eq!(prev_11, Some(11));
        assert!(ch_11);
        assert_eq!(parse_compatibility_mode(&up_11), Some(15));

        // Idempotent when already 15
        let (up_idem, prev_idem, ch_idem) =
            upgrade_compatibility_mode_in_settings(Some(&up_11), 15).unwrap();
        assert_eq!(prev_idem, Some(15));
        assert!(!ch_idem);
        assert_eq!(up_idem, up_11);

        // Missing w:uri on existing compatSetting gets populated while updating val=12 -> 15
        let no_uri_12 = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:compatSetting w:name="compatibilityMode" w:val="12"/></w:compat></w:settings>"#;
        assert_eq!(parse_compatibility_mode(no_uri_12), Some(12));
        let (up_12, prev_12, ch_12) =
            upgrade_compatibility_mode_in_settings(Some(no_uri_12), 15).unwrap();
        verify_well_formed_xml(&up_12).unwrap();
        assert_eq!(prev_12, Some(12));
        assert!(ch_12);
        assert!(up_12.contains(r#"w:uri="http://schemas.microsoft.com/office/word""#));
        assert_eq!(parse_compatibility_mode(&up_12), Some(15));

        // Self-closing <w:compat/>
        let empty_compat = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat/></w:settings>"#;
        assert_eq!(parse_compatibility_mode(empty_compat), None);
        let (up_ec, prev_ec, ch_ec) =
            upgrade_compatibility_mode_in_settings(Some(empty_compat), 15).unwrap();
        verify_well_formed_xml(&up_ec).unwrap();
        assert_eq!(prev_ec, None);
        assert!(ch_ec);
        assert_eq!(parse_compatibility_mode(&up_ec), Some(15));

        // Existing <w:compat> with legacy flags preserves order
        let existing_compat = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:useSingleBorderforContiguousCells/></w:compat></w:settings>"#;
        let (up_c, _, ch_c) =
            upgrade_compatibility_mode_in_settings(Some(existing_compat), 15).unwrap();
        verify_well_formed_xml(&up_c).unwrap();
        assert!(ch_c);
        assert!(
            up_c.find("<w:useSingleBorderforContiguousCells/>").unwrap()
                < up_c.find("<w:compatSetting ").unwrap()
        );

        // Missing <w:compat> inserted in CT_Settings order (after endnotePr, before rsids/mathPr)
        let no_compat = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:defaultTabStop w:val="420"/><w:rsids/><w:mathPr/></w:settings>"#;
        let (up_nc, _, ch_nc) =
            upgrade_compatibility_mode_in_settings(Some(no_compat), 15).unwrap();
        verify_well_formed_xml(&up_nc).unwrap();
        assert!(ch_nc);
        let p_tab = up_nc.find("<w:defaultTabStop").unwrap();
        let p_compat = up_nc.find("<w:compat>").unwrap();
        let p_rsids = up_nc.find("<w:rsids/>").unwrap();
        assert!(p_tab < p_compat && p_compat < p_rsids);
        assert_eq!(parse_compatibility_mode(&up_nc), Some(15));

        // Self-closing <w:settings/>
        let empty_settings = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;
        let (up_es, _, ch_es) =
            upgrade_compatibility_mode_in_settings(Some(empty_settings), 15).unwrap();
        verify_well_formed_xml(&up_es).unwrap();
        assert!(ch_es);
        assert_eq!(parse_compatibility_mode(&up_es), Some(15));

        // Missing settings.xml (None) creates minimal valid word/settings.xml
        let (created, prev_none, ch_none) =
            upgrade_compatibility_mode_in_settings(None, 15).unwrap();
        verify_well_formed_xml(&created).unwrap();
        assert_eq!(prev_none, None);
        assert!(ch_none);
        assert_eq!(parse_compatibility_mode(&created), Some(15));
    }

    #[test]
    fn paired_compat_setting_upgrades_cleanly_and_reports_changed_accurately() {
        let paired_with_uri = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="12"></w:compatSetting></w:compat></w:settings>"#;
        let (up1, prev1, ch1) =
            upgrade_compatibility_mode_in_settings(Some(paired_with_uri), 15).unwrap();
        verify_well_formed_xml(&up1).unwrap();
        assert_eq!(prev1, Some(12));
        assert!(ch1);
        assert_eq!(parse_compatibility_mode(&up1), Some(15));
        assert!(up1.contains(r#"w:val="15"></w:compatSetting>"#));

        let (up1_idem, prev1_idem, ch1_idem) =
            upgrade_compatibility_mode_in_settings(Some(&up1), 15).unwrap();
        assert_eq!(prev1_idem, Some(15));
        assert!(!ch1_idem);
        assert_eq!(up1_idem, up1);

        let paired_missing_uri = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:compatSetting w:name="compatibilityMode" w:val="12"></w:compatSetting></w:compat></w:settings>"#;
        let (up2, prev2, ch2) =
            upgrade_compatibility_mode_in_settings(Some(paired_missing_uri), 15).unwrap();
        verify_well_formed_xml(&up2).unwrap();
        assert_eq!(prev2, Some(12));
        assert!(ch2);
        assert_eq!(parse_compatibility_mode(&up2), Some(15));
        assert!(
            up2.contains(r#"w:uri="http://schemas.microsoft.com/office/word"></w:compatSetting>"#)
        );
    }

    #[test]
    fn ensure_setting_element_ignores_comments_and_enables_false_or_zero() {
        let commented = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><!-- <w:trackRevisions/><w:evenAndOddHeaders/><w:updateFields w:val="true"/> --><w:compat/></w:settings>"#;
        let with_tr = ensure_track_revisions(commented).unwrap().unwrap();
        verify_well_formed_xml(&with_tr).unwrap();
        assert!(with_tr.contains("--><w:trackRevisions/><w:compat/>"));
        assert!(ensure_track_revisions(&with_tr).unwrap().is_none());

        let with_uf = ensure_update_fields(&with_tr).unwrap().unwrap();
        verify_well_formed_xml(&with_uf).unwrap();
        assert!(with_uf.contains(r#"<w:updateFields w:val="true"/><w:compat/>"#));
        assert!(ensure_update_fields(&with_uf).unwrap().is_none());

        let with_eo = ensure_even_and_odd_headers(&with_uf).unwrap().unwrap();
        verify_well_formed_xml(&with_eo).unwrap();
        assert!(with_eo.contains("<w:evenAndOddHeaders/><w:updateFields"));
        assert!(ensure_even_and_odd_headers(&with_eo).unwrap().is_none());

        let disabled = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:trackRevisions w:val="false"></w:trackRevisions><w:evenAndOddHeaders w:val="0"/><w:updateFields w:val="0"/></w:settings>"#;
        let fixed1 = ensure_track_revisions(disabled).unwrap().unwrap();
        let fixed2 = ensure_even_and_odd_headers(&fixed1).unwrap().unwrap();
        let fixed3 = ensure_update_fields(&fixed2).unwrap().unwrap();
        verify_well_formed_xml(&fixed3).unwrap();
        assert_eq!(
            fixed3,
            r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:trackRevisions/><w:evenAndOddHeaders/><w:updateFields w:val="true"/></w:settings>"#
        );
        assert!(ensure_track_revisions(&fixed3).unwrap().is_none());
        assert!(ensure_even_and_odd_headers(&fixed3).unwrap().is_none());
        assert!(ensure_update_fields(&fixed3).unwrap().is_none());

        let truthy_implicit = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:trackRevisions/><w:updateFields w:val="1"/></w:settings>"#;
        assert!(ensure_track_revisions(truthy_implicit).unwrap().is_none());
        assert!(ensure_update_fields(truthy_implicit).unwrap().is_none());
    }

    #[test]
    fn toggles_mirror_margins_and_even_and_odd_headers_in_ct_settings_order() {
        // 1. Create minimal settings.xml from None when enabling, no-op when disabling.
        assert!(set_mirror_margins(None, false).unwrap().is_none());
        assert!(set_even_and_odd_headers(None, false).unwrap().is_none());

        let created_mm = set_mirror_margins(None, true).unwrap().unwrap();
        verify_well_formed_xml(&created_mm).unwrap();
        assert!(parse_mirror_margins(Some(&created_mm)));
        assert!(!parse_even_and_odd_headers(Some(&created_mm)));

        let created_eo = set_even_and_odd_headers(None, true).unwrap().unwrap();
        verify_well_formed_xml(&created_eo).unwrap();
        assert!(parse_even_and_odd_headers(Some(&created_eo)));
        assert!(!parse_mirror_margins(Some(&created_eo)));

        // 2. Self-closing <w:settings/> expands cleanly.
        let empty = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;
        let with_mm = ensure_mirror_margins(empty).unwrap().unwrap();
        verify_well_formed_xml(&with_mm).unwrap();
        assert!(with_mm.contains("<w:mirrorMargins/>"));
        assert!(ensure_mirror_margins(&with_mm).unwrap().is_none());

        // 3. CT_Settings ordering: zoom < mirrorMargins < bordersDoNotSurroundHeader < trackRevisions < evenAndOddHeaders < compat.
        let ordered = r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:zoom w:percent="100"/><w:bordersDoNotSurroundHeader/><w:trackRevisions/><w:compat/></w:settings>"#;
        let step1 = set_mirror_margins(Some(ordered), true).unwrap().unwrap();
        let step2 = set_even_and_odd_headers(Some(&step1), true)
            .unwrap()
            .unwrap();
        verify_well_formed_xml(&step2).unwrap();
        let p_zoom = step2.find("<w:zoom").unwrap();
        let p_mm = step2.find("<w:mirrorMargins/>").unwrap();
        let p_bd = step2.find("<w:bordersDoNotSurroundHeader/>").unwrap();
        let p_tr = step2.find("<w:trackRevisions/>").unwrap();
        let p_eo = step2.find("<w:evenAndOddHeaders/>").unwrap();
        let p_compat = step2.find("<w:compat/>").unwrap();
        assert!(
            p_zoom < p_mm && p_mm < p_bd && p_bd < p_tr && p_tr < p_eo && p_eo < p_compat,
            "{step2}"
        );
        assert!(parse_mirror_margins(Some(&step2)));
        assert!(parse_even_and_odd_headers(Some(&step2)));

        // 4. Disabling removes self-closing and paired tags cleanly and is idempotent.
        let disabled_mm = set_mirror_margins(Some(&step2), false).unwrap().unwrap();
        verify_well_formed_xml(&disabled_mm).unwrap();
        assert!(!parse_mirror_margins(Some(&disabled_mm)));
        assert!(parse_even_and_odd_headers(Some(&disabled_mm)));
        assert!(
            set_mirror_margins(Some(&disabled_mm), false)
                .unwrap()
                .is_none()
        );

        let disabled_both = set_even_and_odd_headers(Some(&disabled_mm), false)
            .unwrap()
            .unwrap();
        verify_well_formed_xml(&disabled_both).unwrap();
        assert!(!parse_even_and_odd_headers(Some(&disabled_both)));
        assert!(
            set_even_and_odd_headers(Some(&disabled_both), false)
                .unwrap()
                .is_none()
        );
        assert_eq!(disabled_both, ordered);

        // 5. Ignores XML comments and mc:Fallback, and handles explicit val="0"/paired tags.
        let commented_and_fallback = concat!(
            r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
            r#"<!-- <w:mirrorMargins/><w:evenAndOddHeaders/> -->"#,
            r#"<mc:AlternateContent><mc:Fallback><w:mirrorMargins/><w:evenAndOddHeaders/></mc:Fallback></mc:AlternateContent>"#,
            r#"<w:mirrorMargins w:val="0"></w:mirrorMargins>"#,
            r#"<w:evenAndOddHeaders w:val="false"/>"#,
            r#"</w:settings>"#
        );
        assert!(!parse_mirror_margins(Some(commented_and_fallback)));
        assert!(!parse_even_and_odd_headers(Some(commented_and_fallback)));

        let stripped1 = set_mirror_margins(Some(commented_and_fallback), false)
            .unwrap()
            .unwrap();
        let stripped2 = set_even_and_odd_headers(Some(&stripped1), false)
            .unwrap()
            .unwrap();
        verify_well_formed_xml(&stripped2).unwrap();
        assert!(stripped2.contains("<!-- <w:mirrorMargins/><w:evenAndOddHeaders/> -->"));
        assert!(
            stripped2
                .contains("<mc:Fallback><w:mirrorMargins/><w:evenAndOddHeaders/></mc:Fallback>")
        );
        assert!(!stripped2.contains(r#"w:val="0""#));
        assert!(!stripped2.contains(r#"w:val="false""#));
    }

    #[test]
    fn settings_namespaces_self_closing_choice_dirty_duplicates_and_order() {
        use crate::verify_well_formed_part_xml;

        // 1. Self-closing <settings/> and <compat/> with default-ns and custom prefix never inject unbound w:
        let def_empty =
            r#"<settings xmlns="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;
        let def_tr = ensure_track_revisions(def_empty).unwrap().unwrap();
        verify_well_formed_part_xml(&def_tr).unwrap();
        assert_eq!(
            def_tr,
            r#"<settings xmlns="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><trackRevisions/></settings>"#
        );

        let def_uf = ensure_update_fields(def_empty).unwrap().unwrap();
        verify_well_formed_part_xml(&def_uf).unwrap();
        assert_eq!(
            def_uf,
            r#"<settings xmlns="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><updateFields val="true"/></settings>"#
        );

        let (def_compat, _, ch_def) =
            upgrade_compatibility_mode_in_settings(Some(def_empty), 15).unwrap();
        verify_well_formed_part_xml(&def_compat).unwrap();
        assert!(ch_def);
        assert_eq!(parse_compatibility_mode(&def_compat), Some(15));
        assert!(!def_compat.contains("w:"));

        let def_self_compat = r#"<settings xmlns="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><compat/></settings>"#;
        let (def_compat2, _, ch_def2) =
            upgrade_compatibility_mode_in_settings(Some(def_self_compat), 15).unwrap();
        verify_well_formed_part_xml(&def_compat2).unwrap();
        assert!(ch_def2);
        assert_eq!(parse_compatibility_mode(&def_compat2), Some(15));

        let custom_ns = r#"<wml:settings xmlns:wml="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><wml:compat><wml:compatSetting wml:name="compatibilityMode" wml:val="12"/></wml:compat></wml:settings>"#;
        let (custom_up, prev_custom, ch_custom) =
            upgrade_compatibility_mode_in_settings(Some(custom_ns), 15).unwrap();
        verify_well_formed_part_xml(&custom_up).unwrap();
        assert_eq!(prev_custom, Some(12));
        assert!(ch_custom);
        assert!(custom_up.contains("wml:uri="));
        assert!(!custom_up.contains("w:uri="));
        assert_eq!(parse_compatibility_mode(&custom_up), Some(15));

        let custom_empty = r#"<wml:settings xmlns:wml="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;
        let custom_tr = ensure_track_revisions(custom_empty).unwrap().unwrap();
        verify_well_formed_part_xml(&custom_tr).unwrap();
        assert_eq!(
            custom_tr,
            r#"<wml:settings xmlns:wml="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><wml:trackRevisions/></wml:settings>"#
        );

        // 2. parse_compatibility_mode and upgrade_compatibility_mode_in_settings agree on <mc:Choice> depth.
        let choice_xml = concat!(
            r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">"#,
            r#"<mc:AlternateContent>"#,
            r#"<mc:Choice Requires="w15"><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="12"/></w:compat></mc:Choice>"#,
            r#"<mc:Fallback><w:compat><w:compatSetting w:name="compatibilityMode" w:val="11"/></w:compat></mc:Fallback>"#,
            r#"</mc:AlternateContent>"#,
            r#"</w:settings>"#,
        );
        assert_eq!(parse_compatibility_mode(choice_xml), Some(12));
        let (choice_up, prev_choice, ch_choice) =
            upgrade_compatibility_mode_in_settings(Some(choice_xml), 15).unwrap();
        verify_well_formed_part_xml(&choice_up).unwrap();
        assert_eq!(prev_choice, Some(12));
        assert!(ch_choice);
        assert_eq!(choice_up.matches("<w:compat>").count(), 2); // 1 in Choice, 1 in Fallback; no duplicate inserted!
        assert_eq!(parse_compatibility_mode(&choice_up), Some(15));
        let (_, prev_choice2, ch_choice2) =
            upgrade_compatibility_mode_in_settings(Some(&choice_up), 15).unwrap();
        assert_eq!(prev_choice2, Some(15));
        assert!(!ch_choice2);

        // 3. remove_update_fields handles default-ns, custom prefix, and tag/end-tag whitespace.
        let def_uf_doc = r#"<settings xmlns="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><updateFields val="true" /><zoom percent="100"/></settings>"#;
        let def_uf_removed = remove_update_fields(def_uf_doc).unwrap().unwrap();
        verify_well_formed_part_xml(&def_uf_removed).unwrap();
        assert_eq!(
            def_uf_removed,
            r#"<settings xmlns="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><zoom percent="100"/></settings>"#
        );

        let paired_ws = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:updateFields w:val="true" ></w:updateFields  ><w:zoom w:percent="100"/></w:settings>"#;
        let paired_ws_removed = remove_update_fields(paired_ws).unwrap().unwrap();
        verify_well_formed_part_xml(&paired_ws_removed).unwrap();
        assert_eq!(
            paired_ws_removed,
            r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:zoom w:percent="100"/></w:settings>"#
        );

        // Nested <w:updateFields> or elements outside <w:settings> are never removed.
        let nested_uf = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:updateFields w:val="true"/></w:compat></w:settings>"#;
        assert!(remove_update_fields(nested_uf).unwrap().is_none());

        let outside_settings = r#"<w:other xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:updateFields w:val="true"/></w:other>"#;
        assert!(remove_update_fields(outside_settings).unwrap().is_none());

        let unclosed_uf = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:updateFields w:val="true">"#;
        assert!(remove_update_fields(unclosed_uf).is_err());

        // 4. strip_dirty_field_attrs handles default-ns, custom prefix, and entity-encoded values.
        let dirty_ns_ent = concat!(
            r#"<document xmlns="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wml="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<body><p>"#,
            r#"<r><fldChar fldCharType="begin" dirty="&#x74;rue"/></r>"#,
            r#"<r><wml:fldChar wml:dirty="1" wml:fldCharType="end"/></r>"#,
            r#"<fldSimple dirty="true" instr="PAGE"/>"#,
            r#"</p></body></document>"#,
        );
        let stripped_ns = strip_dirty_field_attrs(dirty_ns_ent).unwrap().unwrap();
        verify_well_formed_part_xml(&stripped_ns).unwrap();
        assert!(!stripped_ns.contains("dirty"));

        // xmlns:dirty="true" is a namespace declaration, never a dirty field attribute.
        let xmlns_dirty = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:fldChar w:fldCharType="begin" xmlns:dirty="true"/></w:r></w:p></w:body></w:document>"#;
        assert!(strip_dirty_field_attrs(xmlns_dirty).unwrap().is_none());

        // 5. Duplicate disabled settings in ensure_setting_element are collapsed cleanly.
        let dup_disabled = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:trackRevisions w:val="false"/><w:trackRevisions w:val="0"/></w:settings>"#;
        let fixed_dup = ensure_track_revisions(dup_disabled).unwrap().unwrap();
        verify_well_formed_part_xml(&fixed_dup).unwrap();
        assert_eq!(
            fixed_dup,
            r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:trackRevisions/></w:settings>"#
        );

        let mixed_dup = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:trackRevisions/><w:trackRevisions w:val="false"/></w:settings>"#;
        let fixed_mixed = ensure_track_revisions(mixed_dup).unwrap().unwrap();
        verify_well_formed_part_xml(&fixed_mixed).unwrap();
        assert_eq!(
            fixed_mixed,
            r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:trackRevisions/></w:settings>"#
        );

        // 6. All 7 missing CT_Settings elements appear in POST_* tables (placed after compat/updateFields/etc.).
        for elem in [
            "forceUpgrade",
            "captions",
            "readModeInkLockDown",
            "smartTagType",
            "schemaLibrary",
            "shapeDefaults",
            "doNotEmbedSmartTags",
        ] {
            let base = format!(
                r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:{elem}/></w:settings>"#
            );
            let with_mm = ensure_mirror_margins(&base).unwrap().unwrap();
            assert!(
                with_mm.find("<w:mirrorMargins/>").unwrap()
                    < with_mm.find(&format!("<w:{elem}/>")).unwrap(),
                "{elem}: {with_mm}"
            );
            let with_tr = ensure_track_revisions(&base).unwrap().unwrap();
            assert!(
                with_tr.find("<w:trackRevisions/>").unwrap()
                    < with_tr.find(&format!("<w:{elem}/>")).unwrap(),
                "{elem}: {with_tr}"
            );
            let with_eo = ensure_even_and_odd_headers(&base).unwrap().unwrap();
            assert!(
                with_eo.find("<w:evenAndOddHeaders/>").unwrap()
                    < with_eo.find(&format!("<w:{elem}/>")).unwrap(),
                "{elem}: {with_eo}"
            );
            let with_uf = ensure_update_fields(&base).unwrap().unwrap();
            assert!(
                with_uf.find("<w:updateFields ").unwrap()
                    < with_uf.find(&format!("<w:{elem}/>")).unwrap(),
                "{elem}: {with_uf}"
            );
            let (with_compat, _, _) =
                upgrade_compatibility_mode_in_settings(Some(&base), 15).unwrap();
            assert!(
                with_compat.find("<w:compat>").unwrap()
                    < with_compat.find(&format!("<w:{elem}/>")).unwrap(),
                "{elem}: {with_compat}"
            );
        }
    }

    #[test]
    fn document_protection_handles_missing_self_closing_ordering_replacement_and_clear() {
        // 1. Missing settings.xml creates minimal valid XML with CT_Settings order
        let tracked_spec = DocumentProtectionSpec {
            mode: ProtectionMode::TrackedChanges,
            formatting: true,
            password_hash: None,
        };
        let created = set_document_protection(None, &tracked_spec).unwrap();
        verify_well_formed_xml(&created).unwrap();
        assert!(
            created.find("<w:trackRevisions/>").unwrap()
                < created.find("<w:documentProtection ").unwrap()
        );
        let parsed = parse_document_protection(Some(&created));
        assert_eq!(
            parsed,
            DocumentProtectionInfo {
                protected: true,
                mode: ProtectionMode::TrackedChanges,
                enforced: true,
                formatting: true,
                password_protected: false,
            }
        );

        // 2. Self-closing <w:settings .../> expands cleanly
        let self_closing = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;
        let ro_spec = DocumentProtectionSpec {
            mode: ProtectionMode::ReadOnly,
            formatting: false,
            password_hash: None,
        };
        let expanded = set_document_protection(Some(self_closing), &ro_spec).unwrap();
        verify_well_formed_xml(&expanded).unwrap();
        assert!(
            expanded.contains(r#"<w:documentProtection w:edit="readOnly" w:enforcement="1"/>"#)
        );
        assert!(!expanded.contains("trackRevisions"));

        // 3. CT_SETTINGS_ORDER placement: after trackRevisions, before autoFormatOverride / defaultTabStop
        let ordered_in = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><mc:AlternateContent><mc:Choice Requires="w14"><w:autoFormatOverride/></mc:Choice><mc:Fallback><w:documentProtection w:edit="forms" w:enforcement="1"/></mc:Fallback></mc:AlternateContent><w:defaultTabStop w:val="720"/></w:settings>"#;
        // Fallback block is ignored by parse_document_protection
        assert!(!parse_document_protection(Some(ordered_in)).protected);
        let comments_spec = DocumentProtectionSpec {
            mode: ProtectionMode::Comments,
            formatting: false,
            password_hash: Some(AgilePasswordHash {
                crypt_algorithm_sid: 14,
                crypt_spin_count: 100_000,
                hash_b64: "AAAA".to_string(),
                salt_b64: "BBBB".to_string(),
            }),
        };
        let with_comments = set_document_protection(Some(ordered_in), &comments_spec).unwrap();
        verify_well_formed_xml(&with_comments).unwrap();
        assert!(
            with_comments
                .find(r#"<w:documentProtection w:edit="comments""#)
                .unwrap()
                < with_comments.find("<mc:AlternateContent>").unwrap()
        );
        // Preserves <mc:Fallback> untouched
        assert!(with_comments.contains(
            r#"<mc:Fallback><w:documentProtection w:edit="forms" w:enforcement="1"/></mc:Fallback>"#
        ));
        let (info, hash) = parse_document_protection_with_hash(Some(&with_comments));
        assert!(info.protected);
        assert_eq!(info.mode, ProtectionMode::Comments);
        assert!(info.password_protected);
        let hash = hash.unwrap();
        assert_eq!(hash.crypt_algorithm_sid, Some(14));
        assert_eq!(hash.crypt_spin_count, Some(100_000));
        assert_eq!(hash.hash_b64.as_deref(), Some("AAAA"));
        assert_eq!(hash.salt_b64.as_deref(), Some("BBBB"));

        // 4. Replacing existing <w:documentProtection> and enabling trackRevisions
        let replaced = set_document_protection(Some(&with_comments), &tracked_spec).unwrap();
        verify_well_formed_xml(&replaced).unwrap();
        assert!(
            replaced.find("<w:trackRevisions/>").unwrap()
                < replaced
                    .find(r#"<w:documentProtection w:edit="trackedChanges""#)
                    .unwrap()
        );
        assert!(!replaced.contains(r#"w:edit="comments""#));
        assert!(!parse_document_protection(Some(&replaced)).password_protected);

        // 5. Clearing removes top-level <w:documentProtection> while preserving unrelated elements & <mc:Fallback>
        let cleared = clear_document_protection(Some(&replaced)).unwrap().unwrap();
        verify_well_formed_xml(&cleared).unwrap();
        assert!(!parse_document_protection(Some(&cleared)).protected);
        assert!(cleared.contains("<w:trackRevisions/>"));
        assert!(cleared.contains(r#"<w:defaultTabStop w:val="720"/>"#));
        assert!(cleared.contains(
            r#"<mc:Fallback><w:documentProtection w:edit="forms" w:enforcement="1"/></mc:Fallback>"#
        ));
        assert!(clear_document_protection(Some(&cleared)).unwrap().is_none());
    }
}
