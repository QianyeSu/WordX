use quick_xml::Reader;
use quick_xml::events::Event;
use wordx_span::escape_xml_attr;

use crate::ReviewError;

/// A direct child element of an OOXML property container (`w:rPr`, `w:pPr`, `w:sectPr`, etc.).
#[derive(Debug, Clone)]
pub(crate) struct XmlChildElem {
    pub(crate) name: String,
    pub(crate) attrs: Vec<(String, String)>,
    pub(crate) raw_xml: String,
}

fn decode_attrs(e: &quick_xml::events::BytesStart<'_>) -> Vec<(String, String)> {
    e.attributes()
        .flatten()
        .map(|a| {
            let v = wordx_span::decode_attr_value(&a)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| a.value.to_string());
            (a.key.as_ref().to_string(), v)
        })
        .collect()
}

/// Parses direct child elements of an OOXML property container with decoded attributes.
///
/// Captures the container opening tag (normalizing self-closing roots like `<w:sectPr/>`
/// to `<w:sectPr>`) and returns `(open_tag, children)`.
pub(crate) fn parse_direct_children(
    container_xml: &str,
    outer_tag: &str,
) -> Result<(String, Vec<XmlChildElem>), ReviewError> {
    let mut reader = Reader::from_str(container_xml);
    reader.config_mut().trim_text(false);

    let mut open_tag = format!("<{outer_tag}>");
    let mut children = Vec::new();
    let mut depth = 0usize;
    let mut child_start = 0usize;
    let mut child_name = String::new();
    let mut child_attrs: Vec<(String, String)> = Vec::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                if depth == 0 && e.name().as_ref() == outer_tag {
                    open_tag = container_xml[ev_start..ev_end].to_string();
                    depth = 1;
                    continue;
                }
                if depth == 1 {
                    child_start = ev_start;
                    child_name = e.name().as_ref().to_string();
                    child_attrs = decode_attrs(e);
                }
                if depth > 0 {
                    depth += 1;
                }
            }
            Event::Empty(ref e) => {
                if depth == 0 && e.name().as_ref() == outer_tag {
                    open_tag = format!(
                        "{}>",
                        container_xml[ev_start..ev_end]
                            .trim_end_matches("/>")
                            .trim_end()
                    );
                    break;
                } else if depth == 1 {
                    children.push(XmlChildElem {
                        name: e.name().as_ref().to_string(),
                        attrs: decode_attrs(e),
                        raw_xml: container_xml[ev_start..ev_end].to_string(),
                    });
                }
            }
            Event::End(_) if depth > 0 => {
                depth -= 1;
                if depth == 1 {
                    children.push(XmlChildElem {
                        name: std::mem::take(&mut child_name),
                        attrs: std::mem::take(&mut child_attrs),
                        raw_xml: container_xml[child_start..ev_end].to_string(),
                    });
                }
            }
            _ => {}
        }
    }

    Ok((open_tag, children))
}

/// Lightweight direct-child parser that skips attribute decoding.
///
/// Captures the container opening tag (normalizing self-closing roots) and returns
/// `(open_tag, Vec<(tag_name, raw_xml)>)`.
pub(crate) fn parse_raw_children(
    container_xml: &str,
) -> Result<(String, Vec<(String, String)>), ReviewError> {
    let mut reader = Reader::from_str(container_xml);
    reader.config_mut().trim_text(false);

    let mut open_tag = String::new();
    let mut children: Vec<(String, String)> = Vec::new();
    let mut depth = 0usize;
    let mut child_start = 0usize;
    let mut child_name = String::new();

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
                    open_tag = container_xml[ev_start..ev_end].to_string();
                } else if depth == 1 {
                    child_start = ev_start;
                    child_name = e.name().as_ref().to_string();
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                if depth == 0 {
                    open_tag = format!(
                        "{}>",
                        container_xml[ev_start..ev_end]
                            .trim_end_matches("/>")
                            .trim_end()
                    );
                    break;
                } else if depth == 1 {
                    children.push((
                        e.name().as_ref().to_string(),
                        container_xml[ev_start..ev_end].to_string(),
                    ));
                }
            }
            Event::End(_) => {
                if depth == 2 {
                    children.push((
                        std::mem::take(&mut child_name),
                        container_xml[child_start..ev_end].to_string(),
                    ));
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    Ok((open_tag, children))
}

/// Updates an existing attribute in place or appends a new `(key, val)` pair.
pub(crate) fn upsert_attr(attrs: &mut Vec<(String, String)>, key: &str, val: &str) {
    if let Some((_, existing)) = attrs.iter_mut().find(|(k, _)| k == key) {
        *existing = val.to_string();
    } else {
        attrs.push((key.to_string(), val.to_string()));
    }
}

/// Renders a self-closing XML element tag with XML-escaped attribute values.
pub(crate) fn render_empty_tag(name: &str, attrs: &[(String, String)]) -> String {
    let mut s = format!("<{name}");
    for (k, v) in attrs {
        s.push(' ');
        s.push_str(k);
        s.push_str(r#"=""#);
        s.push_str(&escape_xml_attr(v));
        s.push('"');
    }
    s.push_str("/>");
    s
}

/// Upserts a self-closing `XmlChildElem` into `children` in canonical schema rank order.
pub(crate) fn upsert_ranked_elem(
    children: &mut Vec<XmlChildElem>,
    name: &str,
    attrs: Vec<(String, String)>,
    rank_fn: fn(&str) -> u8,
) {
    let raw_xml = render_empty_tag(name, &attrs);
    if let Some(existing) = children.iter_mut().find(|c| c.name == name) {
        existing.attrs = attrs;
        existing.raw_xml = raw_xml;
    } else {
        let rank = rank_fn(name);
        let pos = children
            .iter()
            .position(|c| rank_fn(&c.name) > rank)
            .unwrap_or(children.len());
        children.insert(
            pos,
            XmlChildElem {
                name: name.to_string(),
                attrs,
                raw_xml,
            },
        );
    }
}

/// Upserts a raw `XmlChildElem` (such as `<w:rPrChange>...</w:rPrChange>`) into
/// `children` in canonical schema rank order.
pub(crate) fn upsert_ranked_raw_elem(
    children: &mut Vec<XmlChildElem>,
    name: &str,
    raw_xml: String,
    rank_fn: fn(&str) -> u8,
) {
    if let Some(existing) = children.iter_mut().find(|c| c.name == name) {
        existing.attrs.clear();
        existing.raw_xml = raw_xml;
    } else {
        let rank = rank_fn(name);
        let pos = children
            .iter()
            .position(|c| rank_fn(&c.name) > rank)
            .unwrap_or(children.len());
        children.insert(
            pos,
            XmlChildElem {
                name: name.to_string(),
                attrs: Vec::new(),
                raw_xml,
            },
        );
    }
}

/// Upserts a raw `(tag_name, raw_xml)` child into `children` in canonical schema rank order.
pub(crate) fn upsert_ranked_child(
    children: &mut Vec<(String, String)>,
    name: &str,
    raw_xml: String,
    rank_fn: fn(&str) -> u8,
) {
    if let Some((_, existing_raw)) = children.iter_mut().find(|(n, _)| n == name) {
        *existing_raw = raw_xml;
    } else {
        let rank = rank_fn(name);
        let pos = children
            .iter()
            .position(|(n, _)| rank_fn(n) > rank)
            .unwrap_or(children.len());
        children.insert(pos, (name.to_string(), raw_xml));
    }
}

/// Canonical ECMA-376 `CT_RPr` child element ordering rank.
pub(crate) fn rpr_rank(name: &str) -> u8 {
    match name {
        "w:rStyle" => 1,
        "w:rFonts" => 2,
        "w:b" => 3,
        "w:bCs" => 4,
        "w:i" => 5,
        "w:iCs" => 6,
        "w:caps" => 7,
        "w:smallCaps" => 8,
        "w:strike" => 9,
        "w:dstrike" => 10,
        "w:outline" => 11,
        "w:shadow" => 12,
        "w:emboss" => 13,
        "w:imprint" => 14,
        "w:noProof" => 15,
        "w:snapToGrid" => 16,
        "w:vanish" => 17,
        "w:webHidden" => 18,
        "w:color" => 19,
        "w:spacing" => 20,
        "w:w" => 21,
        "w:kern" => 22,
        "w:position" => 23,
        "w:sz" => 24,
        "w:szCs" => 25,
        "w:highlight" => 26,
        "w:u" => 27,
        "w:effect" => 28,
        "w:bdr" => 29,
        "w:shd" => 30,
        "w:fitText" => 31,
        "w:vertAlign" => 32,
        "w:rtl" => 33,
        "w:cs" => 34,
        "w:em" => 35,
        "w:lang" => 36,
        "w:eastAsianLayout" => 37,
        "w:specVanish" => 38,
        "w:oMath" => 39,
        "w:rPrChange" => 45,
        _ => 40,
    }
}

/// Canonical ECMA-376 `CT_PPr` child element ordering rank.
pub(crate) fn ppr_rank(name: &str) -> u8 {
    match name {
        "w:pStyle" => 1,
        "w:keepNext" => 2,
        "w:keepLines" => 3,
        "w:pageBreakBefore" => 4,
        "w:framePr" => 5,
        "w:widowControl" => 6,
        "w:numPr" => 9,
        "w:suppressLineNumbers" => 10,
        "w:pBdr" => 11,
        "w:shd" => 12,
        "w:tabs" => 13,
        "w:suppressAutoHyphens" => 14,
        "w:kinsoku" => 15,
        "w:wordWrap" => 16,
        "w:overflowPunct" => 17,
        "w:topLinePunct" => 18,
        "w:autoSpaceDE" => 19,
        "w:autoSpaceDN" => 20,
        "w:bidi" => 21,
        "w:adjustRightInd" => 22,
        "w:snapToGrid" => 23,
        "w:spacing" => 24,
        "w:ind" => 25,
        "w:contextualSpacing" => 26,
        "w:mirrorIndents" => 27,
        "w:suppressOverlap" => 28,
        "w:jc" => 29,
        "w:textDirection" => 30,
        "w:textAlignment" => 31,
        "w:textboxTightWrap" => 32,
        "w:outlineLvl" => 33,
        "w:divId" => 34,
        "w:cnfStyle" => 35,
        "w:rPr" => 40,
        "w:sectPr" => 45,
        "w:pPrChange" => 48,
        _ => 36,
    }
}

/// Canonical ECMA-376 `CT_SectPr` child element ordering rank.
pub(crate) fn sect_rank(name: &str) -> u8 {
    match name {
        "w:headerReference" => 1,
        "w:footerReference" => 2,
        "w:footnotePr" => 3,
        "w:endnotePr" => 4,
        "w:type" => 5,
        "w:pgSz" => 6,
        "w:pgMar" => 7,
        "w:paperSrc" => 8,
        "w:pgBorders" => 9,
        "w:lnNumType" => 10,
        "w:pgNumType" => 11,
        "w:cols" => 12,
        "w:formProt" => 13,
        "w:vAlign" => 14,
        "w:noEndnote" => 15,
        "w:titlePg" => 16,
        "w:textDirection" => 17,
        "w:bidi" => 18,
        "w:rtlGutter" => 19,
        "w:docGrid" => 20,
        "w:printerSettings" => 21,
        "w:sectPrChange" => 30,
        _ => 25,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_direct_children_normalizes_self_closing_containers() {
        let (open_bare, children_bare) = parse_direct_children("<w:sectPr/>", "w:sectPr").unwrap();
        assert_eq!(open_bare, "<w:sectPr>");
        assert!(children_bare.is_empty());

        let (open_attrs, children_attrs) =
            parse_direct_children(r#"<w:sectPr w:rsidR="00112233" />"#, "w:sectPr").unwrap();
        assert_eq!(open_attrs, r#"<w:sectPr w:rsidR="00112233">"#);
        assert!(children_attrs.is_empty());

        let (open_raw, raw_children) =
            parse_raw_children(r#"<w:rPr w:rsidR="00AA11BB"/>"#).unwrap();
        assert_eq!(open_raw, r#"<w:rPr w:rsidR="00AA11BB">"#);
        assert!(raw_children.is_empty());
    }

    #[test]
    fn parse_direct_children_decodes_and_roundtrips_escaped_attributes() {
        let xml = r#"<w:rPr><w:rFonts w:ascii="AT&amp;T &lt;Sans&gt;" w:hAnsi="A &quot;B&quot;"/></w:rPr>"#;
        let (open_tag, mut children) = parse_direct_children(xml, "w:rPr").unwrap();
        assert_eq!(open_tag, "<w:rPr>");
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].name, "w:rFonts");
        assert_eq!(
            children[0].attrs,
            vec![
                ("w:ascii".to_string(), "AT&T <Sans>".to_string()),
                ("w:hAnsi".to_string(), "A \"B\"".to_string()),
            ]
        );

        let mut attrs = children[0].attrs.clone();
        upsert_attr(&mut attrs, "w:cs", "X&Y");
        upsert_ranked_elem(&mut children, "w:rFonts", attrs, rpr_rank);
        assert_eq!(
            children[0].raw_xml,
            r#"<w:rFonts w:ascii="AT&amp;T &lt;Sans&gt;" w:hAnsi="A &quot;B&quot;" w:cs="X&amp;Y"/>"#
        );
    }

    #[test]
    fn sect_rank_orders_all_ecma376_elements_and_doc_grid() {
        let ordered = [
            "w:headerReference",
            "w:footerReference",
            "w:footnotePr",
            "w:endnotePr",
            "w:type",
            "w:pgSz",
            "w:pgMar",
            "w:paperSrc",
            "w:pgBorders",
            "w:lnNumType",
            "w:pgNumType",
            "w:cols",
            "w:formProt",
            "w:vAlign",
            "w:noEndnote",
            "w:titlePg",
            "w:textDirection",
            "w:bidi",
            "w:rtlGutter",
            "w:docGrid",
            "w:printerSettings",
            "w:unknownCustomElem",
            "w:sectPrChange",
        ];
        for pair in ordered.windows(2) {
            assert!(
                sect_rank(pair[0]) < sect_rank(pair[1]),
                "expected {} ({}) < {} ({})",
                pair[0],
                sect_rank(pair[0]),
                pair[1],
                sect_rank(pair[1]),
            );
        }
    }
}
