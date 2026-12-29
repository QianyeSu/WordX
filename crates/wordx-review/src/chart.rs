use std::collections::{BTreeMap, BTreeSet, HashMap};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use wordx_span::{
    ByteSpan, PatchSet, decode_attr_value, escape_xml_attr, escape_xml_text, space_preserve_attr,
    verify_well_formed_xml,
};

use crate::ReviewError;
use crate::merge::{MergePackageRead, MergePackageWrite};
use crate::sanitize::resolve_rel_target;

const DRAWINGML_MAIN_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const DEFAULT_SHEET_PATH: &str = "xl/worksheets/sheet1.xml";

const PLOT_CHART_TYPES: &[&str] = &[
    "areaChart",
    "area3DChart",
    "lineChart",
    "line3DChart",
    "stockChart",
    "radarChart",
    "scatterChart",
    "pieChart",
    "pie3DChart",
    "doughnutChart",
    "barChart",
    "bar3DChart",
    "ofPieChart",
    "surfaceChart",
    "surface3DChart",
    "bubbleChart",
];

/// Read-write interface for an embedded `.xlsx` package opened from `word/embeddings/*.xlsx`.
pub trait NestedXlsxPackage {
    fn has_part(&self, name: &str) -> bool;
    fn part_names(&self) -> Vec<String>;
    fn read_part_string(&self, name: &str) -> Result<String, ReviewError>;
    fn set_part_string(&mut self, name: &str, content: &str);
    fn into_bytes(self: Box<Self>) -> Result<Vec<u8>, ReviewError>;
}

/// Summary metadata for a chart listed by `wordx chart list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChartSummary {
    pub chart_index: usize,
    pub part_path: String,
    pub rel_id: Option<String>,
    pub para_index: Option<usize>,
    pub chart_type: String,
    pub title: Option<String>,
    pub series_count: usize,
    pub embedded_xlsx: Option<String>,
}

/// Axis metadata extracted from `<c:plotArea>` (`catAx`, `valAx`, `dateAx`, `serAx`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChartAxisInfo {
    pub axis_type: String,
    pub axis_id: Option<String>,
    pub title: Option<String>,
    pub position: Option<String>,
}

/// Series metadata and cached values extracted from `<c:ser>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChartSeriesInfo {
    pub series_index: usize,
    pub idx: Option<u32>,
    pub order: Option<u32>,
    pub name: Option<String>,
    pub name_formula: Option<String>,
    pub categories: Vec<String>,
    pub categories_formula: Option<String>,
    pub values: Vec<f64>,
    pub values_formula: Option<String>,
}

/// Detailed DrawingML chart inspection report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChartInfo {
    pub chart_index: usize,
    pub part_path: String,
    pub rel_id: Option<String>,
    pub para_index: Option<usize>,
    pub chart_type: String,
    pub chart_types: Vec<String>,
    pub title: Option<String>,
    pub embedded_xlsx: Option<String>,
    pub axes: Vec<ChartAxisInfo>,
    pub series: Vec<ChartSeriesInfo>,
}

/// Surgical update specification for [`update_chart_data`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChartUpdateSpec {
    pub title: Option<String>,
    pub series: Option<usize>,
    pub series_name: Option<String>,
    pub values: Option<Vec<f64>>,
    pub categories: Option<Vec<String>>,
}

/// Structured report returned by [`update_chart_data`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChartUpdateReport {
    pub chart_index: usize,
    pub part_path: String,
    pub series_index: usize,
    pub title_updated: bool,
    pub series_name_updated: bool,
    pub values_count: Option<usize>,
    pub categories_count: Option<usize>,
    pub embedded_xlsx_path: Option<String>,
    pub xlsx_sheet_path: Option<String>,
    pub xlsx_cells_updated: usize,
}

/// Typed cell value written to an embedded `.xlsx` worksheet.
#[derive(Debug, Clone, PartialEq)]
pub enum XlsxCellValue {
    Number(f64),
    Text(String),
}

/// Single cell update targeted at an embedded `.xlsx` worksheet.
#[derive(Debug, Clone, PartialEq)]
pub struct XlsxCellUpdate {
    pub sheet_name: Option<String>,
    pub col: u32,
    pub row: u32,
    pub value: XlsxCellValue,
}

#[derive(Debug, Clone)]
struct DiscoveredChart {
    chart_index: usize,
    part_path: String,
    rel_id: Option<String>,
    para_index: Option<usize>,
    embedded_xlsx: Option<String>,
}

#[derive(Debug, Clone)]
struct RelEntry {
    id: String,
    rel_type: String,
    target: String,
}

fn trim_ascii(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_ascii_whitespace())
}

fn format_chart_number(val: f64) -> String {
    let clean = if val == 0.0 { 0.0 } else { val };
    clean.to_string()
}

/// Parses comma-separated finite floating-point values for `--values`.
pub fn parse_csv_f64_values(csv: &str) -> Result<Vec<f64>, ReviewError> {
    let mut out = Vec::new();
    for (i, part) in csv.split(',').enumerate() {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            return Err(ReviewError::Edit(format!(
                "empty numeric value at position {i} in --values '{csv}'"
            )));
        }
        let v: f64 = trimmed.parse().map_err(|e| {
            ReviewError::Edit(format!(
                "invalid number '{trimmed}' at position {i} in --values: {e}"
            ))
        })?;
        if !v.is_finite() {
            return Err(ReviewError::Edit(format!(
                "non-finite float '{trimmed}' at position {i} is not allowed in chart values"
            )));
        }
        out.push(v);
    }
    if out.is_empty() {
        return Err(ReviewError::Edit(
            "--values must contain at least one finite number".to_string(),
        ));
    }
    Ok(out)
}

/// Parses comma-separated category labels for `--categories`.
pub fn parse_csv_strings(csv: &str) -> Result<Vec<String>, ReviewError> {
    if csv.trim().is_empty() {
        return Err(ReviewError::Edit(
            "--categories must contain at least one item".to_string(),
        ));
    }
    let out: Vec<String> = csv.split(',').map(|s| s.trim().to_string()).collect();
    if out.is_empty() || out.iter().all(|s| s.is_empty()) {
        return Err(ReviewError::Edit(
            "--categories must contain at least one non-empty item".to_string(),
        ));
    }
    Ok(out)
}

fn parse_relationships(rels_xml: &str) -> Result<Vec<RelEntry>, ReviewError> {
    let mut out = Vec::new();
    let mut reader = Reader::from_str(rels_xml);
    reader.config_mut().trim_text(false);
    loop {
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?
        {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let qname = e.name();
                if wordx_span::xml_local_name(qname.as_ref()) != "Relationship" {
                    continue;
                }
                let mut id = None;
                let mut rel_type = None;
                let mut target = None;
                for attr in e.attributes().flatten() {
                    let k = wordx_span::xml_local_name(attr.key.as_ref());
                    let v = decode_attr_value(&attr)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| attr.value.to_string());
                    match k {
                        "Id" => id = Some(v),
                        "Type" => rel_type = Some(v),
                        "Target" => target = Some(v),
                        _ => {}
                    }
                }
                if let (Some(id), Some(target)) = (id, target) {
                    out.push(RelEntry {
                        id,
                        rel_type: rel_type.unwrap_or_default(),
                        target,
                    });
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn chart_rels_path(part_path: &str) -> String {
    let norm = part_path.replace('\\', "/");
    let clean = norm.trim_start_matches('/');
    if let Some((dir, file)) = clean.rsplit_once('/') {
        format!("{dir}/_rels/{file}.rels")
    } else {
        format!("_rels/{clean}.rels")
    }
}

fn natural_chart_sort_key(part_path: &str) -> (u64, String) {
    let base = part_path.rsplit('/').next().unwrap_or(part_path);
    let digits: String = base.chars().filter(|c| c.is_ascii_digit()).collect();
    let num = digits.parse::<u64>().unwrap_or(u64::MAX);
    (num, part_path.to_string())
}

fn find_embedded_xlsx_for_chart<P: MergePackageRead>(
    pkg: &P,
    chart_part: &str,
) -> Result<Option<String>, ReviewError> {
    let rels_part = chart_rels_path(chart_part);
    if !pkg.has_part(&rels_part) {
        return Ok(None);
    }
    let rels_xml = pkg.read_part_string(&rels_part)?;
    let rels = parse_relationships(&rels_xml)?;
    for rel in &rels {
        let lower_target = rel.target.to_ascii_lowercase();
        let is_package_rel = rel.rel_type.ends_with("/package")
            || lower_target.ends_with(".xlsx")
            || lower_target.ends_with(".xlsm");
        if is_package_rel {
            let resolved = resolve_rel_target(chart_part, &rel.target);
            if pkg.has_part(&resolved) {
                return Ok(Some(resolved));
            }
        }
    }
    Ok(None)
}

fn discover_charts<P: MergePackageRead>(pkg: &P) -> Result<Vec<DiscoveredChart>, ReviewError> {
    let mut doc_rels_map: HashMap<String, (String, String)> = HashMap::new();
    let mut doc_rel_order: Vec<(String, String)> = Vec::new();
    if pkg.has_part("word/_rels/document.xml.rels") {
        let rels_xml = pkg.read_part_string("word/_rels/document.xml.rels")?;
        for rel in parse_relationships(&rels_xml)? {
            let resolved = resolve_rel_target("word/document.xml", &rel.target);
            doc_rels_map.insert(rel.id.clone(), (rel.rel_type.clone(), resolved.clone()));
            if rel.rel_type.ends_with("/chart") {
                doc_rel_order.push((rel.id, resolved));
            }
        }
    }

    let mut seen_parts: BTreeSet<String> = BTreeSet::new();
    let mut ordered: Vec<(String, Option<String>, Option<usize>)> = Vec::new();

    if pkg.has_part("word/document.xml") {
        let doc_xml = pkg.read_part_string("word/document.xml")?;
        let mut reader = Reader::from_str(&doc_xml);
        reader.config_mut().trim_text(false);
        let mut body_depth = 0usize;
        let mut current_para: Option<usize> = None;
        let mut next_para = 0usize;
        let mut para_depth = 0usize;

        loop {
            match reader
                .read_event()
                .map_err(|e| ReviewError::Xml(e.to_string()))?
            {
                Event::Eof => break,
                Event::Start(ref e) => {
                    let qname = e.name();
                    let ln = wordx_span::xml_local_name(qname.as_ref());
                    if ln == "body" {
                        body_depth += 1;
                    } else if body_depth > 0 && ln == "p" {
                        if para_depth == 0 {
                            current_para = Some(next_para);
                            next_para += 1;
                        }
                        para_depth += 1;
                    } else if ln == "chart" {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "r:id"
                                || wordx_span::xml_local_name(attr.key.as_ref()) == "id"
                            {
                                let rid = decode_attr_value(&attr)
                                    .map(|c| c.into_owned())
                                    .unwrap_or_else(|_| attr.value.to_string());
                                if let Some((_, target)) = doc_rels_map.get(&rid) {
                                    if pkg.has_part(target) && seen_parts.insert(target.clone()) {
                                        ordered.push((target.clone(), Some(rid), current_para));
                                    }
                                }
                            }
                        }
                    }
                }
                Event::Empty(ref e) => {
                    let qname = e.name();
                    let ln = wordx_span::xml_local_name(qname.as_ref());
                    if body_depth > 0 && ln == "p" && para_depth == 0 {
                        next_para += 1;
                    } else if ln == "chart" {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "r:id"
                                || wordx_span::xml_local_name(attr.key.as_ref()) == "id"
                            {
                                let rid = decode_attr_value(&attr)
                                    .map(|c| c.into_owned())
                                    .unwrap_or_else(|_| attr.value.to_string());
                                if let Some((_, target)) = doc_rels_map.get(&rid) {
                                    if pkg.has_part(target) && seen_parts.insert(target.clone()) {
                                        ordered.push((target.clone(), Some(rid), current_para));
                                    }
                                }
                            }
                        }
                    }
                }
                Event::End(ref e) => {
                    let qname = e.name();
                    let ln = wordx_span::xml_local_name(qname.as_ref());
                    if ln == "p" && para_depth > 0 {
                        para_depth -= 1;
                        if para_depth == 0 {
                            current_para = None;
                        }
                    } else if ln == "body" && body_depth > 0 {
                        body_depth -= 1;
                    }
                }
                _ => {}
            }
        }
    }

    for (rid, part) in doc_rel_order {
        if pkg.has_part(&part) && seen_parts.insert(part.clone()) {
            ordered.push((part, Some(rid), None));
        }
    }

    let mut fallback_parts: Vec<String> = pkg
        .part_names()
        .into_iter()
        .filter(|p| {
            let norm = p.replace('\\', "/");
            let clean = norm.trim_start_matches('/');
            clean.starts_with("word/charts/")
                && !clean.contains("/_rels/")
                && clean.ends_with(".xml")
                && clean
                    .rsplit('/')
                    .next()
                    .is_some_and(|f| f.starts_with("chart"))
        })
        .collect();
    fallback_parts.sort_by_key(|p| natural_chart_sort_key(p));

    for part in fallback_parts {
        if seen_parts.insert(part.clone()) {
            ordered.push((part, None, None));
        }
    }

    let mut out = Vec::with_capacity(ordered.len());
    for (idx, (part_path, rel_id, para_index)) in ordered.into_iter().enumerate() {
        let embedded_xlsx = find_embedded_xlsx_for_chart(pkg, &part_path)?;
        out.push(DiscoveredChart {
            chart_index: idx,
            part_path,
            rel_id,
            para_index,
            embedded_xlsx,
        });
    }
    Ok(out)
}

fn resolve_discovered_chart<'a>(
    charts: &'a [DiscoveredChart],
    index_or_part: &str,
) -> Result<&'a DiscoveredChart, ReviewError> {
    let trimmed = index_or_part.trim();
    if let Ok(idx) = trimmed.parse::<usize>() {
        return charts.get(idx).ok_or_else(|| {
            ReviewError::Edit(format!(
                "chart index {idx} out of range (found {} chart(s))",
                charts.len()
            ))
        });
    }
    let norm = trimmed.replace('\\', "/");
    let clean = norm.trim_start_matches('/');
    charts
        .iter()
        .find(|c| c.part_path == clean || c.part_path.ends_with(&format!("/{clean}")))
        .ok_or_else(|| {
            ReviewError::Edit(format!(
                "chart '{trimmed}' not found (found {} chart(s))",
                charts.len()
            ))
        })
}

fn decode_general_ref_chart(g: &quick_xml::events::BytesRef<'_>) -> Result<String, ReviewError> {
    wordx_span::decode_general_ref(g)
        .map(|s| s.into_owned())
        .map_err(|e| ReviewError::Xml(format!("XML entity unescape error: {e}")))
}

fn attr_val<'a>(
    e: &quick_xml::events::BytesStart<'a>,
    target_local: &str,
) -> Result<Option<String>, ReviewError> {
    for attr in e.attributes().flatten() {
        if wordx_span::xml_local_name(attr.key.as_ref()) == target_local {
            let decoded = decode_attr_value(&attr)
                .map_err(|err| ReviewError::Xml(format!("XML attribute unescape error: {err}")))?;
            return Ok(Some(decoded.into_owned()));
        }
    }
    Ok(None)
}

#[derive(Debug, Clone)]
struct ParsedCacheBlock {
    kind: String, // "strRef", "numRef", "strLit", "numLit", "multiLvlStrRef", "directV"
    container_span: ByteSpan,
    cache_span: Option<ByteSpan>,
    formula: Option<String>,
    formula_span: Option<ByteSpan>,
    format_code_xml: Option<String>,
    points: Vec<(u32, String)>,
}

#[derive(Debug, Clone)]
struct ParsedTitleBlock {
    span: ByteSpan,
    tx_span: Option<ByteSpan>,
    rich_tx_block: Option<ParsedRichBlock>,
    str_ref: Option<ParsedCacheBlock>,
    text: Option<String>,
}

#[derive(Debug, Clone)]
struct ParsedRichBlock {
    p_pr_xml: Option<String>,
    r_pr_xml: Option<String>,
    body_pr_xml: Option<String>,
    lst_style_xml: Option<String>,
}

#[derive(Debug, Clone)]
struct ParsedSeriesBlock {
    series_index: usize,
    is_scatter_or_bubble: bool,
    span: ByteSpan,
    idx: Option<u32>,
    idx_span: Option<ByteSpan>,
    order: Option<u32>,
    order_span: Option<ByteSpan>,
    tx_span: Option<ByteSpan>,
    tx_cache: Option<ParsedCacheBlock>,
    tx_direct_v_span: Option<ByteSpan>,
    cat_span: Option<ByteSpan>,
    cat_tag_name: Option<String>,
    cat_cache: Option<ParsedCacheBlock>,
    val_span: Option<ByteSpan>,
    val_tag_name: Option<String>,
    val_cache: Option<ParsedCacheBlock>,
    name: Option<String>,
    name_formula: Option<String>,
    categories: Vec<String>,
    categories_formula: Option<String>,
    values: Vec<f64>,
    values_formula: Option<String>,
}

#[derive(Debug, Clone)]
struct ParsedChartDoc {
    chart_prefix: String,
    a_prefix: String,
    has_a_xmlns: bool,
    chart_open_end: Option<usize>,
    auto_title_deleted_span: Option<ByteSpan>,
    chart_types: Vec<String>,
    title: Option<ParsedTitleBlock>,
    axes: Vec<ChartAxisInfo>,
    series: Vec<ParsedSeriesBlock>,
}

fn extract_title_text(xml_fragment: &str) -> Result<Option<String>, ReviewError> {
    let mut reader = Reader::from_str(xml_fragment);
    reader.config_mut().trim_text(false);
    let mut paras: Vec<String> = Vec::new();
    let mut cur_para = String::new();
    let mut in_p = false;
    let mut in_a_t = false;
    let mut in_c_v = false;
    let mut cache_vals: Vec<String> = Vec::new();

    loop {
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?
        {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qname = e.name();
                match wordx_span::xml_local_name(qname.as_ref()) {
                    "p" => {
                        in_p = true;
                        cur_para.clear();
                    }
                    "t" => in_a_t = true,
                    "v" => {
                        in_c_v = true;
                        cache_vals.push(String::new());
                    }
                    _ => {}
                }
            }
            Event::End(ref e) => {
                let qname = e.name();
                match wordx_span::xml_local_name(qname.as_ref()) {
                    "p" if in_p => {
                        in_p = false;
                        paras.push(std::mem::take(&mut cur_para));
                    }
                    "t" => in_a_t = false,
                    "v" => in_c_v = false,
                    _ => {}
                }
            }
            Event::Text(ref t) => {
                let s = t.xml10_content();
                if in_a_t {
                    if in_p {
                        cur_para.push_str(&s);
                    } else {
                        paras.push(s.into_owned());
                    }
                } else if in_c_v {
                    if let Some(last) = cache_vals.last_mut() {
                        last.push_str(&s);
                    }
                }
            }
            Event::GeneralRef(ref g) => {
                let s = decode_general_ref_chart(g)?;
                if in_a_t {
                    if in_p {
                        cur_para.push_str(&s);
                    } else {
                        paras.push(s);
                    }
                } else if in_c_v {
                    if let Some(last) = cache_vals.last_mut() {
                        last.push_str(&s);
                    }
                }
            }
            Event::CData(ref c) => {
                let s = c.as_ref();
                if in_a_t {
                    if in_p {
                        cur_para.push_str(s);
                    } else {
                        paras.push(s.to_string());
                    }
                } else if in_c_v {
                    if let Some(last) = cache_vals.last_mut() {
                        last.push_str(s);
                    }
                }
            }
            _ => {}
        }
    }

    if !paras.is_empty() {
        let joined = paras.join("\n");
        if !joined.is_empty() {
            return Ok(Some(joined));
        }
    }
    if !cache_vals.is_empty() {
        let joined = cache_vals.join("\n");
        if !joined.is_empty() {
            return Ok(Some(joined));
        }
    }
    Ok(None)
}

fn parse_rich_preservation(rich_xml: &str) -> Result<ParsedRichBlock, ReviewError> {
    let mut reader = Reader::from_str(rich_xml);
    reader.config_mut().trim_text(false);
    let mut body_pr = None;
    let mut lst_style = None;
    let mut p_pr = None;
    let mut r_pr = None;
    let mut capture: Option<(&str, usize, usize)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Eof => break,
            Event::Empty(ref e) => {
                let qname = e.name();
                let ln = wordx_span::xml_local_name(qname.as_ref());
                if capture.is_none() {
                    if ln == "bodyPr" && body_pr.is_none() {
                        body_pr = Some(rich_xml[ev_start..ev_end].to_string());
                    } else if ln == "lstStyle" && lst_style.is_none() {
                        lst_style = Some(rich_xml[ev_start..ev_end].to_string());
                    } else if ln == "pPr" && p_pr.is_none() {
                        p_pr = Some(rich_xml[ev_start..ev_end].to_string());
                    } else if ln == "rPr" && r_pr.is_none() {
                        r_pr = Some(rich_xml[ev_start..ev_end].to_string());
                    }
                }
            }
            Event::Start(ref e) => {
                if let Some((_, _, ref mut depth)) = capture {
                    *depth += 1;
                } else {
                    let qname = e.name();
                    let ln = wordx_span::xml_local_name(qname.as_ref());
                    let tag = match ln {
                        "bodyPr" if body_pr.is_none() => Some("bodyPr"),
                        "lstStyle" if lst_style.is_none() => Some("lstStyle"),
                        "pPr" if p_pr.is_none() => Some("pPr"),
                        "rPr" if r_pr.is_none() => Some("rPr"),
                        _ => None,
                    };
                    if let Some(name) = tag {
                        capture = Some((name, ev_start, 1));
                    }
                }
            }
            Event::End(_) => {
                if let Some((name, start, ref mut depth)) = capture {
                    *depth -= 1;
                    if *depth == 0 {
                        let frag = rich_xml[start..ev_end].to_string();
                        match name {
                            "bodyPr" => body_pr = Some(frag),
                            "lstStyle" => lst_style = Some(frag),
                            "pPr" => p_pr = Some(frag),
                            "rPr" => r_pr = Some(frag),
                            _ => {}
                        }
                        capture = None;
                    }
                }
            }
            _ => {}
        }
    }

    Ok(ParsedRichBlock {
        p_pr_xml: p_pr,
        r_pr_xml: r_pr,
        body_pr_xml: body_pr,
        lst_style_xml: lst_style,
    })
}

fn parse_cache_container(
    fragment: &str,
    base_offset: usize,
) -> Result<Option<ParsedCacheBlock>, ReviewError> {
    let mut reader = Reader::from_str(fragment);
    reader.config_mut().trim_text(false);

    let mut depth = 0usize;
    let mut container_kind: Option<String> = None;
    let mut container_start = 0usize;
    let mut cache_span: Option<ByteSpan> = None;
    let mut cache_start = 0usize;
    let mut cache_depth = 0usize;
    let mut formula_text = String::new();
    let mut has_formula = false;
    let mut formula_span: Option<ByteSpan> = None;
    let mut formula_start = 0usize;
    let mut in_formula = false;
    let mut format_code_xml: Option<String> = None;
    let mut fmt_start = 0usize;
    let mut in_fmt = false;
    let mut cur_pt_idx: Option<u32> = None;
    let mut cur_pt_val = String::new();
    let mut in_v = false;
    let mut direct_v_start: Option<usize> = None;
    let mut points: Vec<(u32, String)> = Vec::new();
    let mut seq_idx = 0u32;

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
                let ln = wordx_span::xml_local_name(qname.as_ref());

                if depth == 2 && container_kind.is_none() {
                    if matches!(
                        ln,
                        "strRef" | "numRef" | "strLit" | "numLit" | "multiLvlStrRef"
                    ) {
                        container_kind = Some(ln.to_string());
                        container_start = ev_start;
                        if matches!(ln, "strLit" | "numLit") {
                            cache_start = ev_start;
                            cache_depth = depth;
                        }
                    } else if ln == "v" {
                        container_kind = Some("directV".to_string());
                        container_start = ev_start;
                        direct_v_start = Some(ev_start);
                        in_v = true;
                        cur_pt_idx = Some(0);
                        cur_pt_val.clear();
                    }
                } else if container_kind.is_some() {
                    if matches!(ln, "strCache" | "numCache" | "multiLvlStrCache")
                        && cache_depth == 0
                    {
                        cache_start = ev_start;
                        cache_depth = depth;
                    } else if ln == "f" && !in_formula {
                        in_formula = true;
                        has_formula = true;
                        formula_start = ev_start;
                        formula_text.clear();
                    } else if ln == "formatCode" && !in_fmt {
                        in_fmt = true;
                        fmt_start = ev_start;
                    } else if ln == "pt" {
                        let parsed_idx = attr_val(e, "idx")?
                            .and_then(|s| s.trim().parse::<u32>().ok())
                            .unwrap_or(seq_idx);
                        seq_idx += 1;
                        cur_pt_idx = Some(parsed_idx);
                        cur_pt_val.clear();
                    } else if ln == "v" {
                        in_v = true;
                        cur_pt_val.clear();
                    }
                }
            }
            Event::Empty(ref e) => {
                let qname = e.name();
                let ln = wordx_span::xml_local_name(qname.as_ref());
                if depth == 1
                    && matches!(ln, "strCache" | "numCache" | "multiLvlStrCache")
                    && cache_span.is_none()
                {
                    cache_span = Some(ByteSpan {
                        start: base_offset + ev_start,
                        end: base_offset + ev_end,
                    });
                } else if container_kind.is_some()
                    && matches!(ln, "strCache" | "numCache" | "multiLvlStrCache")
                    && cache_span.is_none()
                {
                    cache_span = Some(ByteSpan {
                        start: base_offset + ev_start,
                        end: base_offset + ev_end,
                    });
                } else if ln == "formatCode" && format_code_xml.is_none() {
                    format_code_xml = Some(fragment[ev_start..ev_end].to_string());
                }
            }
            Event::Text(ref t) => {
                let s = t.xml10_content();
                if in_formula {
                    formula_text.push_str(&s);
                } else if in_v {
                    cur_pt_val.push_str(&s);
                }
            }
            Event::GeneralRef(ref g) => {
                let s = decode_general_ref_chart(g)?;
                if in_formula {
                    formula_text.push_str(&s);
                } else if in_v {
                    cur_pt_val.push_str(&s);
                }
            }
            Event::CData(ref c) => {
                let s = c.as_ref();
                if in_formula {
                    formula_text.push_str(s);
                } else if in_v {
                    cur_pt_val.push_str(s);
                }
            }
            Event::End(ref e) => {
                let qname = e.name();
                let ln = wordx_span::xml_local_name(qname.as_ref());
                if ln == "v" && in_v {
                    in_v = false;
                    if let Some(idx) = cur_pt_idx {
                        points.push((idx, std::mem::take(&mut cur_pt_val)));
                    }
                    if direct_v_start.is_some() {
                        let span = ByteSpan {
                            start: base_offset + container_start,
                            end: base_offset + ev_end,
                        };
                        return Ok(Some(ParsedCacheBlock {
                            kind: "directV".to_string(),
                            container_span: span,
                            cache_span: Some(span),
                            formula: None,
                            formula_span: None,
                            format_code_xml: None,
                            points,
                        }));
                    }
                } else if ln == "pt" {
                    cur_pt_idx = None;
                } else if ln == "formatCode" && in_fmt {
                    in_fmt = false;
                    if format_code_xml.is_none() {
                        format_code_xml = Some(fragment[fmt_start..ev_end].to_string());
                    }
                } else if ln == "f" && in_formula {
                    in_formula = false;
                    formula_span = Some(ByteSpan {
                        start: base_offset + formula_start,
                        end: base_offset + ev_end,
                    });
                } else {
                    if cache_depth == depth {
                        cache_span = Some(ByteSpan {
                            start: base_offset + cache_start,
                            end: base_offset + ev_end,
                        });
                        cache_depth = 0;
                    }
                    if depth == 2 && container_kind.is_some() {
                        let container_span = ByteSpan {
                            start: base_offset + container_start,
                            end: base_offset + ev_end,
                        };
                        points.sort_by_key(|(idx, _)| *idx);
                        return Ok(Some(ParsedCacheBlock {
                            kind: container_kind.unwrap_or_default(),
                            container_span,
                            cache_span,
                            formula: if has_formula {
                                Some(formula_text.trim().to_string())
                            } else {
                                None
                            },
                            formula_span,
                            format_code_xml,
                            points,
                        }));
                    }
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    Ok(None)
}

fn parse_chart_doc(chart_xml: &str) -> Result<ParsedChartDoc, ReviewError> {
    let mut reader = Reader::from_str(chart_xml);
    reader.config_mut().trim_text(false);

    let mut chart_prefix = "c:".to_string();
    let mut a_prefix = "a:".to_string();
    let mut has_a_xmlns = false;
    let mut chart_open_end = None;
    let mut auto_title_deleted_start: Option<usize> = None;
    let mut auto_title_deleted_span = None;
    let mut chart_types = Vec::new();
    let mut cur_plot_chart_type: Option<String> = None;
    let mut axes = Vec::new();
    let mut series_list = Vec::new();
    let mut chart_title: Option<ParsedTitleBlock> = None;

    let mut elem_stack: Vec<String> = Vec::new();
    let mut in_chart_title: Option<usize> = None; // start offset
    let mut chart_title_tx_span: Option<ByteSpan> = None;
    let mut chart_title_tx_start: Option<usize> = None;

    let mut in_axis: Option<(String, usize)> = None; // (axis_type, start_offset)
    let mut axis_id: Option<String> = None;
    let mut axis_pos: Option<String> = None;
    let mut axis_title_start: Option<usize> = None;
    let mut axis_title: Option<String> = None;

    let mut in_series: Option<(usize, usize, bool)> = None; // (series_index, start_offset, is_scatter_or_bubble)
    let mut cur_ser_idx: Option<u32> = None;
    let mut cur_ser_idx_span: Option<ByteSpan> = None;
    let mut cur_ser_order: Option<u32> = None;
    let mut cur_ser_order_span: Option<ByteSpan> = None;
    let mut cur_ser_child_cap: Option<(&'static str, String, usize)> = None;
    let mut cur_ser_tx_span: Option<ByteSpan> = None;
    let mut cur_ser_cat_span: Option<(ByteSpan, String)> = None;
    let mut cur_ser_val_span: Option<(ByteSpan, String)> = None;

    let mut chart_depth = 0usize; // depth relative to <c:chart>
    let mut plot_depth = 0usize; // depth relative to <c:plotArea>
    let mut ser_depth = 0usize; // depth relative to <c:ser>

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qname = e.name();
                let full_name = qname.as_ref().to_string();
                let ln = wordx_span::xml_local_name(qname.as_ref()).to_string();

                if elem_stack.is_empty() && ln == "chartSpace" {
                    chart_prefix = if let Some(pos) = full_name.find(':') {
                        format!("{}:", &full_name[..pos])
                    } else {
                        String::new()
                    };
                    for attr in e.attributes().flatten() {
                        let k = attr.key.as_ref();
                        let v = attr.value.as_ref();
                        if v == DRAWINGML_MAIN_NS {
                            if let Some(pfx) = k.strip_prefix("xmlns:") {
                                a_prefix = format!("{pfx}:");
                                has_a_xmlns = true;
                            } else if k == "xmlns" {
                                a_prefix = String::new();
                                has_a_xmlns = true;
                            }
                        }
                    }
                }

                elem_stack.push(ln.clone());

                if ln == "chart" && chart_depth == 0 {
                    chart_depth = elem_stack.len();
                    chart_open_end = Some(ev_end);
                    if let Some(pos) = full_name.find(':') {
                        chart_prefix = format!("{}:", &full_name[..pos]);
                    }
                } else if chart_depth > 0 && elem_stack.len() == chart_depth + 1 {
                    if ln == "title" {
                        in_chart_title = Some(ev_start);
                        chart_title_tx_span = None;
                        chart_title_tx_start = None;
                    } else if ln == "autoTitleDeleted" {
                        let is_deleted = attr_val(e, "val")?
                            .is_none_or(|v| v == "1" || v.eq_ignore_ascii_case("true"));
                        if is_deleted {
                            auto_title_deleted_start = Some(ev_start);
                        }
                    } else if ln == "plotArea" {
                        plot_depth = elem_stack.len();
                    }
                } else if in_chart_title.is_some()
                    && elem_stack.len() == chart_depth + 2
                    && ln == "tx"
                {
                    chart_title_tx_start = Some(ev_start);
                } else if plot_depth > 0 && elem_stack.len() == plot_depth + 1 {
                    if PLOT_CHART_TYPES.contains(&ln.as_str()) {
                        cur_plot_chart_type = Some(ln.clone());
                        chart_types.push(ln);
                    } else if matches!(ln.as_str(), "catAx" | "valAx" | "dateAx" | "serAx") {
                        in_axis = Some((ln, ev_start));
                        axis_id = None;
                        axis_pos = None;
                        axis_title_start = None;
                        axis_title = None;
                    }
                } else if in_axis.is_some() && elem_stack.len() == plot_depth + 2 && ln == "title" {
                    axis_title_start = Some(ev_start);
                } else if plot_depth > 0
                    && in_series.is_none()
                    && elem_stack.len() == plot_depth + 2
                    && ln == "ser"
                {
                    ser_depth = elem_stack.len();
                    let is_scatter_or_bubble = matches!(
                        cur_plot_chart_type.as_deref(),
                        Some("scatterChart" | "bubbleChart")
                    );
                    in_series = Some((series_list.len(), ev_start, is_scatter_or_bubble));
                    cur_ser_idx = None;
                    cur_ser_idx_span = None;
                    cur_ser_order = None;
                    cur_ser_order_span = None;
                    cur_ser_child_cap = None;
                    cur_ser_tx_span = None;
                    cur_ser_cat_span = None;
                    cur_ser_val_span = None;
                } else if ser_depth > 0 && elem_stack.len() == ser_depth + 1 {
                    match ln.as_str() {
                        "tx" => cur_ser_child_cap = Some(("tx", full_name, ev_start)),
                        "cat" | "xVal" => cur_ser_child_cap = Some(("cat", full_name, ev_start)),
                        "val" | "yVal" => cur_ser_child_cap = Some(("val", full_name, ev_start)),
                        _ => {}
                    }
                }
            }
            Event::Empty(ref e) => {
                let qname = e.name();
                let ln = wordx_span::xml_local_name(qname.as_ref());
                let full_name = qname.as_ref().to_string();

                if chart_depth > 0 && elem_stack.len() == chart_depth {
                    if ln == "title" && in_chart_title.is_none() && chart_title.is_none() {
                        let span = ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        };
                        chart_title = Some(ParsedTitleBlock {
                            span,
                            tx_span: None,
                            rich_tx_block: None,
                            str_ref: None,
                            text: None,
                        });
                    } else if ln == "autoTitleDeleted" {
                        let is_deleted = attr_val(e, "val")?
                            .is_none_or(|v| v == "1" || v.eq_ignore_ascii_case("true"));
                        if is_deleted {
                            auto_title_deleted_span = Some(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                        }
                    }
                } else if plot_depth > 0
                    && elem_stack.len() == plot_depth
                    && PLOT_CHART_TYPES.contains(&ln)
                {
                    chart_types.push(ln.to_string());
                } else if in_axis.is_some() && elem_stack.len() == plot_depth + 1 {
                    if ln == "axId" {
                        axis_id = attr_val(e, "val")?;
                    } else if ln == "axPos" {
                        axis_pos = attr_val(e, "val")?;
                    }
                } else if ser_depth > 0 && elem_stack.len() == ser_depth {
                    match ln {
                        "idx" => {
                            cur_ser_idx = attr_val(e, "val")?.and_then(|s| s.trim().parse().ok());
                            cur_ser_idx_span = Some(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                        }
                        "order" => {
                            cur_ser_order = attr_val(e, "val")?.and_then(|s| s.trim().parse().ok());
                            cur_ser_order_span = Some(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                        }
                        "tx" => {
                            cur_ser_tx_span = Some(ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            });
                        }
                        "cat" | "xVal" => {
                            cur_ser_cat_span = Some((
                                ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                full_name,
                            ));
                        }
                        "val" | "yVal" => {
                            cur_ser_val_span = Some((
                                ByteSpan {
                                    start: ev_start,
                                    end: ev_end,
                                },
                                full_name,
                            ));
                        }
                        _ => {}
                    }
                }
            }
            Event::End(ref e) => {
                let qname = e.name();
                let ln = wordx_span::xml_local_name(qname.as_ref());
                let cur_depth = elem_stack.len();

                if chart_depth > 0 && cur_depth == chart_depth + 1 && ln == "autoTitleDeleted" {
                    if let Some(s) = auto_title_deleted_start.take() {
                        auto_title_deleted_span = Some(ByteSpan {
                            start: s,
                            end: ev_end,
                        });
                    }
                } else if in_chart_title.is_some() && cur_depth == chart_depth + 2 && ln == "tx" {
                    if let Some(tx_start) = chart_title_tx_start.take() {
                        chart_title_tx_span = Some(ByteSpan {
                            start: tx_start,
                            end: ev_end,
                        });
                    }
                } else if in_chart_title.is_some() && cur_depth == chart_depth + 1 && ln == "title"
                {
                    if let Some(t_start) = in_chart_title.take() {
                        let span = ByteSpan {
                            start: t_start,
                            end: ev_end,
                        };
                        let frag = &chart_xml[span.start..span.end];
                        let text = extract_title_text(frag)?;
                        let rich_tx_block = if let Some(tx_sp) = chart_title_tx_span {
                            let tx_frag = &chart_xml[tx_sp.start..tx_sp.end];
                            if tx_frag.contains("rich") {
                                Some(parse_rich_preservation(tx_frag)?)
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        let str_ref = if let Some(tx_sp) = chart_title_tx_span {
                            parse_cache_container(&chart_xml[tx_sp.start..tx_sp.end], tx_sp.start)?
                                .filter(|c| c.kind == "strRef")
                        } else {
                            None
                        };
                        chart_title = Some(ParsedTitleBlock {
                            span,
                            tx_span: chart_title_tx_span,
                            rich_tx_block,
                            str_ref,
                            text,
                        });
                    }
                } else if in_axis.is_some() && cur_depth == plot_depth + 2 && ln == "title" {
                    if let Some(t_start) = axis_title_start.take() {
                        axis_title = extract_title_text(&chart_xml[t_start..ev_end])?;
                    }
                } else if in_axis.is_some() && cur_depth == plot_depth + 1 {
                    if let Some((axis_type, _)) = in_axis.take() {
                        axes.push(ChartAxisInfo {
                            axis_type,
                            axis_id: axis_id.take(),
                            title: axis_title.take(),
                            position: axis_pos.take(),
                        });
                    }
                } else if ser_depth > 0 && cur_depth == ser_depth + 1 {
                    if let Some((kind, tag_name, c_start)) = cur_ser_child_cap.take() {
                        let sp = ByteSpan {
                            start: c_start,
                            end: ev_end,
                        };
                        match kind {
                            "tx" => cur_ser_tx_span = Some(sp),
                            "cat" => cur_ser_cat_span = Some((sp, tag_name)),
                            "val" => cur_ser_val_span = Some((sp, tag_name)),
                            _ => {}
                        }
                    } else if ln == "idx" && cur_ser_idx_span.is_none() {
                        cur_ser_idx_span = Some(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    } else if ln == "order" && cur_ser_order_span.is_none() {
                        cur_ser_order_span = Some(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    }
                } else if ser_depth > 0 && cur_depth == ser_depth && ln == "ser" {
                    if let Some((series_index, ser_start, is_scatter_or_bubble)) = in_series.take()
                    {
                        let span = ByteSpan {
                            start: ser_start,
                            end: ev_end,
                        };
                        let tx_cache = if let Some(tx_sp) = cur_ser_tx_span {
                            parse_cache_container(&chart_xml[tx_sp.start..tx_sp.end], tx_sp.start)?
                        } else {
                            None
                        };
                        let tx_direct_v_span = tx_cache
                            .as_ref()
                            .filter(|c| c.kind == "directV")
                            .map(|c| c.container_span);
                        let name = tx_cache
                            .as_ref()
                            .and_then(|c| c.points.first().map(|(_, v)| v.clone()));
                        let name_formula = tx_cache.as_ref().and_then(|c| c.formula.clone());

                        let cat_cache = if let Some((cat_sp, _)) = cur_ser_cat_span.as_ref() {
                            parse_cache_container(
                                &chart_xml[cat_sp.start..cat_sp.end],
                                cat_sp.start,
                            )?
                        } else {
                            None
                        };
                        let categories: Vec<String> = cat_cache
                            .as_ref()
                            .map(|c| c.points.iter().map(|(_, v)| v.clone()).collect())
                            .unwrap_or_default();
                        let categories_formula = cat_cache.as_ref().and_then(|c| c.formula.clone());

                        let val_cache = if let Some((val_sp, _)) = cur_ser_val_span.as_ref() {
                            parse_cache_container(
                                &chart_xml[val_sp.start..val_sp.end],
                                val_sp.start,
                            )?
                        } else {
                            None
                        };
                        let values: Vec<f64> = val_cache
                            .as_ref()
                            .map(|c| {
                                c.points
                                    .iter()
                                    .filter_map(|(_, v)| v.trim().parse::<f64>().ok())
                                    .collect()
                            })
                            .unwrap_or_default();
                        let values_formula = val_cache.as_ref().and_then(|c| c.formula.clone());
                        let cat_span = cur_ser_cat_span.as_ref().map(|(sp, _)| *sp);
                        let cat_tag_name = cur_ser_cat_span.take().map(|(_, t)| t);
                        let val_span = cur_ser_val_span.as_ref().map(|(sp, _)| *sp);
                        let val_tag_name = cur_ser_val_span.take().map(|(_, t)| t);

                        series_list.push(ParsedSeriesBlock {
                            series_index,
                            is_scatter_or_bubble,
                            span,
                            idx: cur_ser_idx,
                            idx_span: cur_ser_idx_span,
                            order: cur_ser_order,
                            order_span: cur_ser_order_span,
                            tx_span: cur_ser_tx_span,
                            tx_cache,
                            tx_direct_v_span,
                            cat_span,
                            cat_tag_name,
                            cat_cache,
                            val_span,
                            val_tag_name,
                            val_cache,
                            name,
                            name_formula,
                            categories,
                            categories_formula,
                            values,
                            values_formula,
                        });
                    }
                    ser_depth = 0;
                }

                if cur_depth == plot_depth {
                    plot_depth = 0;
                }
                if cur_depth == chart_depth {
                    chart_depth = 0;
                }
                elem_stack.pop();
            }
            _ => {}
        }
    }

    Ok(ParsedChartDoc {
        chart_prefix,
        a_prefix,
        has_a_xmlns,
        chart_open_end,
        auto_title_deleted_span,
        chart_types,
        title: chart_title,
        axes,
        series: series_list,
    })
}

/// Parses a single `word/charts/chart*.xml` into structured [`ChartInfo`].
pub fn parse_chart_xml(
    chart_xml: &str,
    chart_index: usize,
    part_path: &str,
    rel_id: Option<String>,
    para_index: Option<usize>,
    embedded_xlsx: Option<String>,
) -> Result<ChartInfo, ReviewError> {
    let parsed = parse_chart_doc(chart_xml)?;
    let chart_type = parsed
        .chart_types
        .first()
        .cloned()
        .unwrap_or_else(|| "unknown".to_string());
    let series = parsed
        .series
        .into_iter()
        .map(|s| ChartSeriesInfo {
            series_index: s.series_index,
            idx: s.idx,
            order: s.order,
            name: s.name,
            name_formula: s.name_formula,
            categories: s.categories,
            categories_formula: s.categories_formula,
            values: s.values,
            values_formula: s.values_formula,
        })
        .collect();

    Ok(ChartInfo {
        chart_index,
        part_path: part_path.to_string(),
        rel_id,
        para_index,
        chart_type,
        chart_types: parsed.chart_types,
        title: parsed.title.and_then(|t| t.text),
        embedded_xlsx,
        axes: parsed.axes,
        series,
    })
}

/// Lists all native DrawingML charts in a `.docx` package.
pub fn list_charts<P: MergePackageRead>(pkg: &P) -> Result<Vec<ChartSummary>, ReviewError> {
    let discovered = discover_charts(pkg)?;
    let mut out = Vec::with_capacity(discovered.len());
    for d in discovered {
        let xml = pkg.read_part_string(&d.part_path)?;
        let info = parse_chart_xml(
            &xml,
            d.chart_index,
            &d.part_path,
            d.rel_id,
            d.para_index,
            d.embedded_xlsx,
        )?;
        out.push(ChartSummary {
            chart_index: info.chart_index,
            part_path: info.part_path,
            rel_id: info.rel_id,
            para_index: info.para_index,
            chart_type: info.chart_type,
            title: info.title,
            series_count: info.series.len(),
            embedded_xlsx: info.embedded_xlsx,
        });
    }
    Ok(out)
}

/// Inspects a single chart by 0-based index or archive part path (`word/charts/chart1.xml`).
pub fn inspect_chart<P: MergePackageRead>(
    pkg: &P,
    index_or_part: &str,
) -> Result<ChartInfo, ReviewError> {
    let discovered = discover_charts(pkg)?;
    let target = resolve_discovered_chart(&discovered, index_or_part)?;
    let xml = pkg.read_part_string(&target.part_path)?;
    parse_chart_xml(
        &xml,
        target.chart_index,
        &target.part_path,
        target.rel_id.clone(),
        target.para_index,
        target.embedded_xlsx.clone(),
    )
}

#[derive(Debug, Clone)]
struct ExcelRange {
    sheet_name: Option<String>,
    start_col_str: String,
    start_col: u32,
    start_row: u32,
    end_col_str: String,
    end_col: u32,
    end_row: u32,
    start_col_abs: bool,
    start_row_abs: bool,
    end_col_abs: bool,
    end_row_abs: bool,
    raw_sheet_prefix: String,
    is_range: bool,
}

fn col_letters_to_index(letters: &str) -> Option<u32> {
    if letters.is_empty() || !letters.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let mut col = 0u32;
    for b in letters.bytes() {
        let d = (b.to_ascii_uppercase() - b'A') as u32 + 1;
        col = col.checked_mul(26)?.checked_add(d)?;
    }
    Some(col)
}

fn index_to_col_letters(mut col: u32) -> String {
    let mut chars = Vec::new();
    while col > 0 {
        let rem = (col - 1) % 26;
        chars.push((b'A' + rem as u8) as char);
        col = (col - 1) / 26;
    }
    chars.into_iter().rev().collect()
}

fn parse_cell_coord(token: &str) -> Option<(bool, String, u32, bool, u32)> {
    let t = token.trim();
    if t.is_empty() {
        return None;
    }
    let bytes = t.as_bytes();
    let mut pos = 0usize;
    let col_abs = if bytes.get(pos) == Some(&b'$') {
        pos += 1;
        true
    } else {
        false
    };
    let col_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_alphabetic() {
        pos += 1;
    }
    let col_str = &t[col_start..pos];
    let col = col_letters_to_index(col_str)?;
    let row_abs = if bytes.get(pos) == Some(&b'$') {
        pos += 1;
        true
    } else {
        false
    };
    let row_str = &t[pos..];
    if row_str.is_empty() || !row_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let row: u32 = row_str.parse().ok()?;
    if row == 0 {
        return None;
    }
    Some((col_abs, col_str.to_ascii_uppercase(), col, row_abs, row))
}

fn parse_excel_formula(formula: &str) -> Option<ExcelRange> {
    let trimmed = formula.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Split on the LAST '!' to separate sheet prefix from cell/range reference.
    let (sheet_name, raw_sheet_prefix, ref_part) = if let Some(bang) = trimmed.rfind('!') {
        let raw_pfx = &trimmed[..bang];
        let unquoted = if raw_pfx.starts_with('\'') && raw_pfx.ends_with('\'') && raw_pfx.len() >= 2
        {
            raw_pfx[1..raw_pfx.len() - 1].replace("''", "'")
        } else {
            raw_pfx.to_string()
        };
        let after_wb = if let Some(after_bracket) = unquoted.strip_prefix('[')
            && let Some(close) = after_bracket.find(']')
        {
            &after_bracket[close + 1..]
        } else {
            &unquoted
        };
        let cleaned_sheet =
            if after_wb.starts_with('\'') && after_wb.ends_with('\'') && after_wb.len() >= 2 {
                after_wb[1..after_wb.len() - 1].replace("''", "'")
            } else {
                after_wb.to_string()
            };
        (
            Some(cleaned_sheet),
            format!("{raw_pfx}!"),
            &trimmed[bang + 1..],
        )
    } else {
        (None, String::new(), trimmed)
    };

    if let Some((a, b)) = ref_part.split_once(':') {
        let (sc_abs, sc_str, sc, sr_abs, sr) = parse_cell_coord(a)?;
        let (ec_abs, ec_str, ec, er_abs, er) = parse_cell_coord(b)?;
        Some(ExcelRange {
            sheet_name,
            start_col_str: sc_str,
            start_col: sc,
            start_row: sr,
            end_col_str: ec_str,
            end_col: ec,
            end_row: er,
            start_col_abs: sc_abs,
            start_row_abs: sr_abs,
            end_col_abs: ec_abs,
            end_row_abs: er_abs,
            raw_sheet_prefix,
            is_range: true,
        })
    } else {
        let (sc_abs, sc_str, sc, sr_abs, sr) = parse_cell_coord(ref_part)?;
        Some(ExcelRange {
            sheet_name,
            start_col_str: sc_str.clone(),
            start_col: sc,
            start_row: sr,
            end_col_str: sc_str,
            end_col: sc,
            end_row: sr,
            start_col_abs: sc_abs,
            start_row_abs: sr_abs,
            end_col_abs: sc_abs,
            end_row_abs: sr_abs,
            raw_sheet_prefix,
            is_range: false,
        })
    }
}

impl ExcelRange {
    fn resized_formula(&self, new_len: usize) -> Option<String> {
        if new_len == 0 {
            return None;
        }
        let _ = self.is_range;
        let n = new_len as u32;
        if self.start_col == self.end_col && self.start_row <= self.end_row {
            let old_len = self.end_row - self.start_row + 1;
            if old_len == n {
                return None;
            }
            let new_end_row = self.start_row + n - 1;
            let sc_d = if self.start_col_abs { "$" } else { "" };
            let sr_d = if self.start_row_abs { "$" } else { "" };
            let ec_d = if self.end_col_abs { "$" } else { "" };
            let er_d = if self.end_row_abs { "$" } else { "" };
            return Some(format!(
                "{}{sc_d}{}{sr_d}{}:{ec_d}{}{er_d}{new_end_row}",
                self.raw_sheet_prefix, self.start_col_str, self.start_row, self.end_col_str
            ));
        }
        if self.start_row == self.end_row && self.start_col <= self.end_col {
            let old_len = self.end_col - self.start_col + 1;
            if old_len == n {
                return None;
            }
            let new_end_col = index_to_col_letters(self.start_col + n - 1);
            let sc_d = if self.start_col_abs { "$" } else { "" };
            let sr_d = if self.start_row_abs { "$" } else { "" };
            let ec_d = if self.end_col_abs { "$" } else { "" };
            let er_d = if self.end_row_abs { "$" } else { "" };
            return Some(format!(
                "{}{sc_d}{}{sr_d}{}:{ec_d}{new_end_col}{er_d}{}",
                self.raw_sheet_prefix, self.start_col_str, self.start_row, self.end_row
            ));
        }
        None
    }

    fn cell_coords(&self, count: usize) -> Vec<(u32, u32)> {
        let mut out = Vec::with_capacity(count);
        if self.start_row == self.end_row && self.start_col != self.end_col {
            for i in 0..count {
                out.push((self.start_col + i as u32, self.start_row));
            }
        } else {
            for i in 0..count {
                out.push((self.start_col, self.start_row + i as u32));
            }
        }
        out
    }
}

fn build_rich_title_inner_xml(
    a_pfx: &str,
    c_pfx: &str,
    title_text: &str,
    rich: Option<&ParsedRichBlock>,
) -> String {
    let body_pr = rich
        .and_then(|r| r.body_pr_xml.clone())
        .unwrap_or_else(|| format!("<{a_pfx}bodyPr/>"));
    let lst_style = rich
        .and_then(|r| r.lst_style_xml.clone())
        .unwrap_or_else(|| format!("<{a_pfx}lstStyle/>"));
    let p_pr = rich.and_then(|r| r.p_pr_xml.as_deref()).unwrap_or("");
    let r_pr = rich.and_then(|r| r.r_pr_xml.as_deref()).unwrap_or("");
    let escaped = escape_xml_text(title_text);
    let sp = space_preserve_attr(title_text);
    format!(
        "<{c_pfx}tx><{c_pfx}rich>{body_pr}{lst_style}<{a_pfx}p>{p_pr}<{a_pfx}r>{r_pr}<{a_pfx}t{sp}>{escaped}</{a_pfx}t></{a_pfx}r></{a_pfx}p></{c_pfx}rich></{c_pfx}tx>"
    )
}

fn build_str_cache_xml(c_pfx: &str, values: &[String]) -> String {
    let mut xml = format!(
        "<{c_pfx}strCache><{c_pfx}ptCount val=\"{}\"/>",
        values.len()
    );
    for (idx, val) in values.iter().enumerate() {
        let escaped = escape_xml_text(val);
        let sp = space_preserve_attr(val);
        xml.push_str(&format!(
            "<{c_pfx}pt idx=\"{idx}\"><{c_pfx}v{sp}>{escaped}</{c_pfx}v></{c_pfx}pt>"
        ));
    }
    xml.push_str(&format!("</{c_pfx}strCache>"));
    xml
}

fn build_multi_lvl_str_cache_xml(c_pfx: &str, values: &[String]) -> String {
    let mut xml = format!(
        "<{c_pfx}multiLvlStrCache><{c_pfx}ptCount val=\"{}\"/><{c_pfx}lvl>",
        values.len()
    );
    for (idx, val) in values.iter().enumerate() {
        let escaped = escape_xml_text(val);
        let sp = space_preserve_attr(val);
        xml.push_str(&format!(
            "<{c_pfx}pt idx=\"{idx}\"><{c_pfx}v{sp}>{escaped}</{c_pfx}v></{c_pfx}pt>"
        ));
    }
    xml.push_str(&format!("</{c_pfx}lvl></{c_pfx}multiLvlStrCache>"));
    xml
}

fn build_num_cache_xml(c_pfx: &str, fmt_xml: Option<&str>, values: &[f64]) -> String {
    let fmt = fmt_xml.unwrap_or("");
    let mut xml = format!(
        "<{c_pfx}numCache>{fmt}<{c_pfx}ptCount val=\"{}\"/>",
        values.len()
    );
    for (idx, val) in values.iter().enumerate() {
        let formatted = format_chart_number(*val);
        xml.push_str(&format!(
            "<{c_pfx}pt idx=\"{idx}\"><{c_pfx}v>{formatted}</{c_pfx}v></{c_pfx}pt>"
        ));
    }
    xml.push_str(&format!("</{c_pfx}numCache>"));
    xml
}

fn build_str_lit_xml(c_pfx: &str, values: &[String]) -> String {
    let mut xml = format!("<{c_pfx}strLit><{c_pfx}ptCount val=\"{}\"/>", values.len());
    for (idx, val) in values.iter().enumerate() {
        let escaped = escape_xml_text(val);
        let sp = space_preserve_attr(val);
        xml.push_str(&format!(
            "<{c_pfx}pt idx=\"{idx}\"><{c_pfx}v{sp}>{escaped}</{c_pfx}v></{c_pfx}pt>"
        ));
    }
    xml.push_str(&format!("</{c_pfx}strLit>"));
    xml
}

fn build_num_lit_xml(c_pfx: &str, fmt_xml: Option<&str>, values: &[f64]) -> String {
    let fmt = fmt_xml.unwrap_or("");
    let mut xml = format!(
        "<{c_pfx}numLit>{fmt}<{c_pfx}ptCount val=\"{}\"/>",
        values.len()
    );
    for (idx, val) in values.iter().enumerate() {
        let formatted = format_chart_number(*val);
        xml.push_str(&format!(
            "<{c_pfx}pt idx=\"{idx}\"><{c_pfx}v>{formatted}</{c_pfx}v></{c_pfx}pt>"
        ));
    }
    xml.push_str(&format!("</{c_pfx}numLit>"));
    xml
}

fn replace_cache_in_ref(
    patches: &mut PatchSet,
    c_pfx: &str,
    cache: &ParsedCacheBlock,
    new_cache_xml: String,
) {
    if let Some(cs) = cache.cache_span {
        patches.replace(cs, new_cache_xml);
    } else if let Some(fs) = cache.formula_span {
        patches.insert_at(fs.end, new_cache_xml);
    } else {
        // Fallback: insert right before closing tag of container.
        let _ = c_pfx;
        patches.replace(cache.container_span, new_cache_xml);
    }
}

fn ensure_drawingml_a_xmlns(xml: String, a_pfx: &str) -> Result<String, ReviewError> {
    if a_pfx != "a:" {
        return Ok(xml);
    }
    let mut reader = Reader::from_str(&xml);
    reader.config_mut().trim_text(false);
    let mut chart_space_end: Option<usize> = None;
    let mut has_xmlns_a = false;
    loop {
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?
        {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let qn = e.name();
                if wordx_span::xml_local_name(qn.as_ref()) == "chartSpace" {
                    let ev_end = reader.buffer_position() as usize;
                    let is_empty = xml[..ev_end].ends_with("/>");
                    chart_space_end = Some(if is_empty {
                        ev_end.saturating_sub(2)
                    } else {
                        ev_end.saturating_sub(1)
                    });
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "xmlns:a" {
                            has_xmlns_a = true;
                        }
                    }
                    break;
                }
            }
            _ => {}
        }
    }
    if has_xmlns_a {
        return Ok(xml);
    }
    let Some(open_end) = chart_space_end else {
        return Ok(xml);
    };
    let mut out = String::with_capacity(xml.len() + 64);
    out.push_str(&xml[..open_end]);
    out.push_str(&format!(r#" xmlns:a="{DRAWINGML_MAIN_NS}""#));
    out.push_str(&xml[open_end..]);
    verify_well_formed_xml(&out)?;
    Ok(out)
}

fn resolve_sheet_path_for_name(
    xlsx: &dyn NestedXlsxPackage,
    sheet_name: Option<&str>,
) -> Result<String, ReviewError> {
    let mut sheet_rid: Option<String> = None;
    let mut first_sheet_rid: Option<String> = None;
    if xlsx.has_part("xl/workbook.xml") {
        let wb_xml = xlsx.read_part_string("xl/workbook.xml")?;
        let mut reader = Reader::from_str(&wb_xml);
        reader.config_mut().trim_text(false);
        loop {
            match reader
                .read_event()
                .map_err(|e| ReviewError::Xml(e.to_string()))?
            {
                Event::Eof => break,
                Event::Start(ref e) | Event::Empty(ref e) => {
                    let qname = e.name();
                    if wordx_span::xml_local_name(qname.as_ref()) != "sheet" {
                        continue;
                    }
                    let name = attr_val(e, "name")?;
                    let mut rid = None;
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "r:id"
                            || wordx_span::xml_local_name(attr.key.as_ref()) == "id"
                        {
                            let val = decode_attr_value(&attr)
                                .map(|c| c.into_owned())
                                .unwrap_or_else(|_| attr.value.to_string());
                            if val.starts_with("rId") || rid.is_none() {
                                rid = Some(val);
                            }
                        }
                    }
                    if first_sheet_rid.is_none() {
                        first_sheet_rid = rid.clone();
                    }
                    if let (Some(wanted), Some(found_name)) = (sheet_name, name.as_deref()) {
                        if found_name == wanted || found_name.eq_ignore_ascii_case(wanted) {
                            sheet_rid = rid;
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let wanted_rid = sheet_rid.or(first_sheet_rid);
    if let Some(rid) = wanted_rid {
        if xlsx.has_part("xl/_rels/workbook.xml.rels") {
            let rels_xml = xlsx.read_part_string("xl/_rels/workbook.xml.rels")?;
            for rel in parse_relationships(&rels_xml)? {
                if rel.id == rid {
                    let resolved = resolve_rel_target("xl/workbook.xml", &rel.target);
                    if xlsx.has_part(&resolved) {
                        return Ok(resolved);
                    }
                }
            }
        }
    }

    if xlsx.has_part(DEFAULT_SHEET_PATH) {
        return Ok(DEFAULT_SHEET_PATH.to_string());
    }
    let mut worksheets: Vec<String> = xlsx
        .part_names()
        .into_iter()
        .filter(|p| p.starts_with("xl/worksheets/") && p.ends_with(".xml"))
        .collect();
    worksheets.sort();
    worksheets.into_iter().next().ok_or_else(|| {
        ReviewError::Edit("embedded .xlsx contains no xl/worksheets/*.xml part".to_string())
    })
}

fn rebuild_attrs_without(raw_open_tag: &str, skip_keys: &[&str]) -> Result<String, ReviewError> {
    let mut reader = Reader::from_str(raw_open_tag);
    reader.config_mut().trim_text(false);
    loop {
        match reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?
        {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let mut out = String::new();
                for attr in e.attributes().flatten() {
                    let key_str = attr.key.as_ref();
                    let ln = wordx_span::xml_local_name(key_str);
                    if skip_keys.contains(&ln) {
                        continue;
                    }
                    let val_str = decode_attr_value(&attr).map_err(|err| {
                        ReviewError::Xml(format!("XML attribute unescape error: {err}"))
                    })?;
                    out.push(' ');
                    out.push_str(key_str);
                    out.push_str("=\"");
                    out.push_str(&escape_xml_attr(val_str.as_ref()));
                    out.push('"');
                }
                return Ok(out);
            }
            _ => {}
        }
    }
    Ok(String::new())
}

#[derive(Debug, Clone)]
struct ExistingSheetCell {
    open_tag: String,
    raw_xml: String,
}

#[derive(Debug, Clone)]
struct ExistingSheetRow {
    row: u32,
    extra_attrs: String,
    cells: BTreeMap<u32, ExistingSheetCell>,
}

/// Surgically updates cells inside an embedded `.xlsx` worksheet XML (`<sheetData>`).
///
/// Numeric cells preserve any style (`s="..."`) attribute and emit `<v>{num}</v>` without `t="..."`.
/// String cells emit `t="inlineStr"` with `<is><t>...</t></is>` so `xl/sharedStrings.xml`
/// stays untouched and Excel/Word never hit stale shared-string index mismatches.
pub fn update_xlsx_worksheet_cells(
    sheet_xml: &str,
    updates: &[XlsxCellUpdate],
) -> Result<(String, usize), ReviewError> {
    if updates.is_empty() {
        return Ok((sheet_xml.to_string(), 0));
    }

    let mut reader = Reader::from_str(sheet_xml);
    reader.config_mut().trim_text(false);

    let mut elem_stack: Vec<String> = Vec::new();
    let mut sheet_data_span: Option<ByteSpan> = None;
    let mut sheet_data_start: Option<usize> = None;
    let mut sheet_data_depth = 0usize;
    let mut sheet_pfx = String::new();

    let mut rows: BTreeMap<u32, ExistingSheetRow> = BTreeMap::new();
    let mut cur_row: Option<(u32, String, BTreeMap<u32, ExistingSheetCell>, u32)> = None;
    let mut cur_cell: Option<(u32, String, usize)> = None;
    let mut fallback_row_num = 1u32;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| ReviewError::Xml(e.to_string()))?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qname = e.name();
                let full_name = qname.as_ref().to_string();
                let ln = wordx_span::xml_local_name(qname.as_ref()).to_string();
                elem_stack.push(ln.clone());

                if ln == "sheetData" && sheet_data_start.is_none() {
                    sheet_pfx = if let Some(pos) = full_name.find(':') {
                        format!("{}:", &full_name[..pos])
                    } else {
                        String::new()
                    };
                    sheet_data_start = Some(ev_start);
                    sheet_data_depth = elem_stack.len();
                } else if sheet_data_depth > 0
                    && elem_stack.len() == sheet_data_depth + 1
                    && ln == "row"
                {
                    let r_num = attr_val(e, "r")?
                        .and_then(|s| s.trim().parse::<u32>().ok())
                        .unwrap_or(fallback_row_num);
                    fallback_row_num = r_num + 1;
                    let extra_attrs =
                        rebuild_attrs_without(&sheet_xml[ev_start..ev_end], &["r", "spans"])?;
                    cur_row = Some((r_num, extra_attrs, BTreeMap::new(), 1));
                } else if let Some((_, _, _, ref mut next_col)) = cur_row {
                    if elem_stack.len() == sheet_data_depth + 2 && ln == "c" {
                        let col = attr_val(e, "r")?
                            .and_then(|ref_str| parse_cell_coord(&ref_str).map(|(_, _, c, _, _)| c))
                            .unwrap_or(*next_col);
                        *next_col = col + 1;
                        let open_tag = sheet_xml[ev_start..ev_end].to_string();
                        cur_cell = Some((col, open_tag, ev_start));
                    }
                }
            }
            Event::Empty(ref e) => {
                let qname = e.name();
                let full_name = qname.as_ref().to_string();
                let ln = wordx_span::xml_local_name(qname.as_ref());
                if ln == "sheetData" && sheet_data_span.is_none() {
                    sheet_pfx = if let Some(pos) = full_name.find(':') {
                        format!("{}:", &full_name[..pos])
                    } else {
                        String::new()
                    };
                    sheet_data_span = Some(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                } else if sheet_data_depth > 0
                    && elem_stack.len() == sheet_data_depth
                    && ln == "row"
                {
                    let r_num = attr_val(e, "r")?
                        .and_then(|s| s.trim().parse::<u32>().ok())
                        .unwrap_or(fallback_row_num);
                    fallback_row_num = r_num + 1;
                    let extra_attrs =
                        rebuild_attrs_without(&sheet_xml[ev_start..ev_end], &["r", "spans"])?;
                    rows.entry(r_num).or_insert(ExistingSheetRow {
                        row: r_num,
                        extra_attrs,
                        cells: BTreeMap::new(),
                    });
                } else if let Some((_, _, ref mut cells, ref mut next_col)) = cur_row {
                    if elem_stack.len() == sheet_data_depth + 1 && ln == "c" {
                        let col = attr_val(e, "r")?
                            .and_then(|ref_str| parse_cell_coord(&ref_str).map(|(_, _, c, _, _)| c))
                            .unwrap_or(*next_col);
                        *next_col = col + 1;
                        let raw = sheet_xml[ev_start..ev_end].to_string();
                        cells.insert(
                            col,
                            ExistingSheetCell {
                                open_tag: raw.clone(),
                                raw_xml: raw,
                            },
                        );
                    }
                }
            }
            Event::End(ref e) => {
                let qname = e.name();
                let ln = wordx_span::xml_local_name(qname.as_ref());
                let cur_depth = elem_stack.len();

                if cur_depth == sheet_data_depth + 2 && ln == "c" {
                    if let (Some((col, open_tag, c_start)), Some((_, _, cells, _))) =
                        (cur_cell.take(), cur_row.as_mut())
                    {
                        cells.insert(
                            col,
                            ExistingSheetCell {
                                open_tag,
                                raw_xml: sheet_xml[c_start..ev_end].to_string(),
                            },
                        );
                    }
                } else if cur_depth == sheet_data_depth + 1 && ln == "row" {
                    if let Some((row, extra_attrs, cells, _)) = cur_row.take() {
                        rows.insert(
                            row,
                            ExistingSheetRow {
                                row,
                                extra_attrs,
                                cells,
                            },
                        );
                    }
                } else if sheet_data_depth > 0 && cur_depth == sheet_data_depth && ln == "sheetData"
                {
                    if let Some(sd_start) = sheet_data_start.take() {
                        sheet_data_span = Some(ByteSpan {
                            start: sd_start,
                            end: ev_end,
                        });
                    }
                    sheet_data_depth = 0;
                }

                elem_stack.pop();
            }
            _ => {}
        }
    }

    let Some(sd_span) = sheet_data_span else {
        return Err(ReviewError::Edit(
            "embedded .xlsx worksheet does not contain <sheetData>".to_string(),
        ));
    };

    let mut updated_count = 0usize;
    for upd in updates {
        let row_entry = rows.entry(upd.row).or_insert_with(|| ExistingSheetRow {
            row: upd.row,
            extra_attrs: String::new(),
            cells: BTreeMap::new(),
        });
        let cell_ref = format!("{}{}", index_to_col_letters(upd.col), upd.row);
        let preserved_attrs = if let Some(existing) = row_entry.cells.get(&upd.col) {
            rebuild_attrs_without(&existing.open_tag, &["r", "t"])?
        } else {
            String::new()
        };

        let new_cell_xml = match &upd.value {
            XlsxCellValue::Number(val) => {
                let num = format_chart_number(*val);
                format!(
                    "<{sheet_pfx}c r=\"{cell_ref}\"{preserved_attrs}><{sheet_pfx}v>{num}</{sheet_pfx}v></{sheet_pfx}c>"
                )
            }
            XlsxCellValue::Text(text) => {
                let escaped = escape_xml_text(text);
                let sp = space_preserve_attr(text);
                format!(
                    "<{sheet_pfx}c r=\"{cell_ref}\"{preserved_attrs} t=\"inlineStr\"><{sheet_pfx}is><{sheet_pfx}t{sp}>{escaped}</{sheet_pfx}t></{sheet_pfx}is></{sheet_pfx}c>"
                )
            }
        };

        row_entry.cells.insert(
            upd.col,
            ExistingSheetCell {
                open_tag: String::new(),
                raw_xml: new_cell_xml,
            },
        );
        updated_count += 1;
    }

    let mut new_sheet_data = format!("<{sheet_pfx}sheetData>");
    for row in rows.values() {
        new_sheet_data.push_str(&format!(
            "<{sheet_pfx}row r=\"{}\"{}>",
            row.row, row.extra_attrs
        ));
        for cell in row.cells.values() {
            new_sheet_data.push_str(&cell.raw_xml);
        }
        new_sheet_data.push_str(&format!("</{sheet_pfx}row>"));
    }
    new_sheet_data.push_str(&format!("</{sheet_pfx}sheetData>"));

    let mut patches = PatchSet::new();
    patches.replace(sd_span, new_sheet_data);
    let updated_xml = patches.apply(sheet_xml)?;
    verify_well_formed_xml(&updated_xml)?;
    Ok((updated_xml, updated_count))
}

/// Surgically updates a native DrawingML chart's title, series name, cached categories/values,
/// range formulas (`<c:f>`), and linked embedded `.xlsx` workbook (if present).
pub fn update_chart_data<P, F>(
    pkg: &mut P,
    index_or_part: &str,
    spec: &ChartUpdateSpec,
    mut open_xlsx: F,
) -> Result<ChartUpdateReport, ReviewError>
where
    P: MergePackageWrite,
    F: FnMut(&[u8]) -> Result<Box<dyn NestedXlsxPackage>, ReviewError>,
{
    if spec.title.is_none()
        && spec.series_name.is_none()
        && spec.values.is_none()
        && spec.categories.is_none()
    {
        return Err(ReviewError::Edit(
            "chart update-data requires at least one of --title, --series-name, --values, or --categories".to_string(),
        ));
    }
    if let Some(ref vals) = spec.values {
        if vals.is_empty() {
            return Err(ReviewError::Edit(
                "--values must contain at least one finite number".to_string(),
            ));
        }
        for (i, v) in vals.iter().enumerate() {
            if !v.is_finite() {
                return Err(ReviewError::Edit(format!(
                    "non-finite value at index {i} is not allowed"
                )));
            }
        }
    }
    if let Some(ref cats) = spec.categories {
        if cats.is_empty() {
            return Err(ReviewError::Edit(
                "--categories must contain at least one label".to_string(),
            ));
        }
    }

    let discovered = discover_charts(pkg)?;
    let target = resolve_discovered_chart(&discovered, index_or_part)?.clone();
    let chart_xml = pkg.read_part_string(&target.part_path)?;
    let parsed = parse_chart_doc(&chart_xml)?;
    let series_idx = spec.series.unwrap_or(0);
    let needs_series = spec.series.is_some()
        || spec.series_name.is_some()
        || spec.values.is_some()
        || spec.categories.is_some();
    let target_ser = if needs_series {
        Some(parsed.series.get(series_idx).ok_or_else(|| {
            ReviewError::Edit(format!(
                "series index {series_idx} out of range (chart has {} series)",
                parsed.series.len()
            ))
        })?)
    } else {
        parsed.series.get(series_idx)
    };

    let c_pfx = &parsed.chart_prefix;
    let a_pfx = &parsed.a_prefix;
    let mut patches = PatchSet::new();
    let mut pending_inserts: BTreeMap<usize, String> = BTreeMap::new();
    let mut need_a_xmlns = false;
    let mut xlsx_updates: Vec<XlsxCellUpdate> = Vec::new();
    let mut title_updated = false;
    let mut series_name_updated = false;
    let mut values_count = None;
    let mut categories_count = None;

    // 1. Update chart title (--title)
    if let Some(ref new_title) = spec.title {
        title_updated = true;
        if let Some(atd_span) = parsed.auto_title_deleted_span {
            patches.replace(atd_span, format!("<{c_pfx}autoTitleDeleted val=\"0\"/>"));
        }
        if let Some(ref t_block) = parsed.title {
            if let Some(ref str_ref) = t_block.str_ref {
                let new_cache = build_str_cache_xml(c_pfx, std::slice::from_ref(new_title));
                replace_cache_in_ref(&mut patches, c_pfx, str_ref, new_cache);
                if let Some(ref f) = str_ref.formula {
                    if let Some(rng) = parse_excel_formula(f) {
                        xlsx_updates.push(XlsxCellUpdate {
                            sheet_name: rng.sheet_name,
                            col: rng.start_col,
                            row: rng.start_row,
                            value: XlsxCellValue::Text(new_title.clone()),
                        });
                    }
                }
            } else if let Some(tx_sp) = t_block.tx_span {
                need_a_xmlns = true;
                let tx_xml = build_rich_title_inner_xml(
                    a_pfx,
                    c_pfx,
                    new_title,
                    t_block.rich_tx_block.as_ref(),
                );
                patches.replace(tx_sp, tx_xml);
            } else {
                need_a_xmlns = true;
                let tx_xml = build_rich_title_inner_xml(a_pfx, c_pfx, new_title, None);
                patches.replace(
                    t_block.span,
                    format!("<{c_pfx}title>{tx_xml}<{c_pfx}overlay val=\"0\"/></{c_pfx}title>"),
                );
            }
        } else if let Some(open_end) = parsed.chart_open_end {
            need_a_xmlns = true;
            let tx_xml = build_rich_title_inner_xml(a_pfx, c_pfx, new_title, None);
            patches.insert_at(
                open_end,
                format!("<{c_pfx}title>{tx_xml}<{c_pfx}overlay val=\"0\"/></{c_pfx}title>"),
            );
        } else {
            return Err(ReviewError::Edit(format!(
                "chart '{}' has no <c:chart> container to place title",
                target.part_path
            )));
        }
    }

    // 2. Update series name (--series-name)
    if let Some(ref new_name) = spec.series_name
        && let Some(target_ser) = target_ser
    {
        series_name_updated = true;
        if let Some(ref cache) = target_ser.tx_cache {
            if cache.kind == "strRef" {
                let new_cache = build_str_cache_xml(c_pfx, std::slice::from_ref(new_name));
                replace_cache_in_ref(&mut patches, c_pfx, cache, new_cache);
                if let Some(ref f) = cache.formula {
                    if let Some(rng) = parse_excel_formula(f) {
                        xlsx_updates.push(XlsxCellUpdate {
                            sheet_name: rng.sheet_name,
                            col: rng.start_col,
                            row: rng.start_row,
                            value: XlsxCellValue::Text(new_name.clone()),
                        });
                    }
                } else if target.embedded_xlsx.is_some() {
                    xlsx_updates.push(XlsxCellUpdate {
                        sheet_name: None,
                        col: 2 + series_idx as u32,
                        row: 1,
                        value: XlsxCellValue::Text(new_name.clone()),
                    });
                }
            } else if let Some(v_sp) = target_ser.tx_direct_v_span {
                let sp = space_preserve_attr(new_name);
                patches.replace(
                    v_sp,
                    format!("<{c_pfx}v{sp}>{}</{c_pfx}v>", escape_xml_text(new_name)),
                );
                if target.embedded_xlsx.is_some() {
                    xlsx_updates.push(XlsxCellUpdate {
                        sheet_name: None,
                        col: 2 + series_idx as u32,
                        row: 1,
                        value: XlsxCellValue::Text(new_name.clone()),
                    });
                }
            } else if let Some(tx_sp) = target_ser.tx_span {
                let sp = space_preserve_attr(new_name);
                patches.replace(
                    tx_sp,
                    format!(
                        "<{c_pfx}tx><{c_pfx}v{sp}>{}</{c_pfx}v></{c_pfx}tx>",
                        escape_xml_text(new_name)
                    ),
                );
            }
        } else if let Some(tx_sp) = target_ser.tx_span {
            let sp = space_preserve_attr(new_name);
            patches.replace(
                tx_sp,
                format!(
                    "<{c_pfx}tx><{c_pfx}v{sp}>{}</{c_pfx}v></{c_pfx}tx>",
                    escape_xml_text(new_name)
                ),
            );
            if target.embedded_xlsx.is_some() {
                xlsx_updates.push(XlsxCellUpdate {
                    sheet_name: None,
                    col: 2 + series_idx as u32,
                    row: 1,
                    value: XlsxCellValue::Text(new_name.clone()),
                });
            }
        } else {
            let insert_pos = target_ser
                .order_span
                .map(|s| s.end)
                .or_else(|| target_ser.idx_span.map(|s| s.end))
                .ok_or_else(|| {
                    ReviewError::Edit("target <c:ser> is missing insertion anchor".to_string())
                })?;
            let sp = space_preserve_attr(new_name);
            pending_inserts
                .entry(insert_pos)
                .or_default()
                .push_str(&format!(
                    "<{c_pfx}tx><{c_pfx}v{sp}>{}</{c_pfx}v></{c_pfx}tx>",
                    escape_xml_text(new_name)
                ));
            if target.embedded_xlsx.is_some() {
                xlsx_updates.push(XlsxCellUpdate {
                    sheet_name: None,
                    col: 2 + series_idx as u32,
                    row: 1,
                    value: XlsxCellValue::Text(new_name.clone()),
                });
            }
        }
    }

    // 3. Update categories (--categories)
    if let Some(ref cats) = spec.categories
        && let Some(target_ser) = target_ser
    {
        categories_count = Some(cats.len());
        let target_cat_formula = target_ser.categories_formula.as_deref();
        // Keep other series whose <c:cat> shares the identical formula in lockstep so axes stay coherent.
        let mut cat_series_indices = vec![series_idx];
        if let Some(f) = target_cat_formula {
            for (idx, ser) in parsed.series.iter().enumerate() {
                if idx != series_idx && ser.categories_formula.as_deref() == Some(f) {
                    cat_series_indices.push(idx);
                }
            }
        }
        let mut recorded_xlsx_cats = false;
        for ser_i in cat_series_indices {
            let ser = &parsed.series[ser_i];
            let all_numeric = cats
                .iter()
                .all(|c| trim_ascii(c).parse::<f64>().is_ok_and(|n| n.is_finite()));
            if let Some(ref cache) = ser.cat_cache {
                let write_numeric_xlsx = all_numeric
                    && (matches!(cache.kind.as_str(), "numRef" | "numLit")
                        || ser
                            .cat_tag_name
                            .as_deref()
                            .is_some_and(|t| wordx_span::xml_local_name(t) == "xVal"));
                if cache.kind == "numRef" && !all_numeric {
                    // Convert <c:numRef> to <c:strRef> cleanly so string categories are schema-valid.
                    let formula_str = cache.formula.as_deref().and_then(|f| {
                        parse_excel_formula(f)
                            .and_then(|r| r.resized_formula(cats.len()))
                            .or_else(|| Some(f.to_string()))
                    });
                    let f_xml = formula_str
                        .as_deref()
                        .map(|f| format!("<{c_pfx}f>{}</{c_pfx}f>", escape_xml_text(f)))
                        .unwrap_or_default();
                    let sc_xml = build_str_cache_xml(c_pfx, cats);
                    patches.replace(
                        cache.container_span,
                        format!("<{c_pfx}strRef>{f_xml}{sc_xml}</{c_pfx}strRef>"),
                    );
                } else if cache.kind == "numRef" && all_numeric {
                    let nums: Vec<f64> = cats
                        .iter()
                        .filter_map(|c| trim_ascii(c).parse::<f64>().ok())
                        .collect();
                    if let (Some(f), Some(f_sp)) = (&cache.formula, cache.formula_span) {
                        if let Some(rng) = parse_excel_formula(f) {
                            if let Some(resized) = rng.resized_formula(cats.len()) {
                                patches.replace(
                                    f_sp,
                                    format!("<{c_pfx}f>{}</{c_pfx}f>", escape_xml_text(&resized)),
                                );
                            }
                        }
                    }
                    let nc_xml =
                        build_num_cache_xml(c_pfx, cache.format_code_xml.as_deref(), &nums);
                    replace_cache_in_ref(&mut patches, c_pfx, cache, nc_xml);
                } else if cache.kind == "numLit" && all_numeric {
                    let nums: Vec<f64> = cats
                        .iter()
                        .filter_map(|c| trim_ascii(c).parse::<f64>().ok())
                        .collect();
                    patches.replace(
                        cache.container_span,
                        build_num_lit_xml(c_pfx, cache.format_code_xml.as_deref(), &nums),
                    );
                } else if cache.kind == "strLit" || cache.kind == "numLit" {
                    patches.replace(cache.container_span, build_str_lit_xml(c_pfx, cats));
                } else {
                    if let (Some(f), Some(f_sp)) = (&cache.formula, cache.formula_span) {
                        if let Some(rng) = parse_excel_formula(f) {
                            if let Some(resized) = rng.resized_formula(cats.len()) {
                                patches.replace(
                                    f_sp,
                                    format!("<{c_pfx}f>{}</{c_pfx}f>", escape_xml_text(&resized)),
                                );
                            }
                        }
                    }
                    let sc_xml = if cache.kind == "multiLvlStrRef" {
                        build_multi_lvl_str_cache_xml(c_pfx, cats)
                    } else {
                        build_str_cache_xml(c_pfx, cats)
                    };
                    replace_cache_in_ref(&mut patches, c_pfx, cache, sc_xml);
                }

                if !recorded_xlsx_cats && target.embedded_xlsx.is_some() {
                    recorded_xlsx_cats = true;
                    let make_xlsx_val = |cat: &String| {
                        if write_numeric_xlsx && let Ok(num) = trim_ascii(cat).parse::<f64>() {
                            XlsxCellValue::Number(num)
                        } else {
                            XlsxCellValue::Text(cat.clone())
                        }
                    };
                    if let Some(rng) = cache.formula.as_deref().and_then(parse_excel_formula) {
                        for ((col, row), cat) in rng.cell_coords(cats.len()).into_iter().zip(cats) {
                            xlsx_updates.push(XlsxCellUpdate {
                                sheet_name: rng.sheet_name.clone(),
                                col,
                                row,
                                value: make_xlsx_val(cat),
                            });
                        }
                    } else {
                        for (i, cat) in cats.iter().enumerate() {
                            xlsx_updates.push(XlsxCellUpdate {
                                sheet_name: None,
                                col: 1,
                                row: 2 + i as u32,
                                value: make_xlsx_val(cat),
                            });
                        }
                    }
                }
            } else if let Some(cat_sp) = ser.cat_span {
                let tag = ser.cat_tag_name.clone().unwrap_or_else(|| {
                    if ser.is_scatter_or_bubble {
                        format!("{c_pfx}xVal")
                    } else {
                        format!("{c_pfx}cat")
                    }
                });
                let write_numeric_xlsx = ser.is_scatter_or_bubble && all_numeric;
                let lit = if write_numeric_xlsx {
                    let nums: Vec<f64> = cats
                        .iter()
                        .filter_map(|c| trim_ascii(c).parse::<f64>().ok())
                        .collect();
                    build_num_lit_xml(c_pfx, None, &nums)
                } else {
                    build_str_lit_xml(c_pfx, cats)
                };
                patches.replace(cat_sp, format!("<{tag}>{lit}</{tag}>"));
                if !recorded_xlsx_cats && target.embedded_xlsx.is_some() {
                    recorded_xlsx_cats = true;
                    for (i, cat) in cats.iter().enumerate() {
                        let val =
                            if write_numeric_xlsx && let Ok(num) = trim_ascii(cat).parse::<f64>() {
                                XlsxCellValue::Number(num)
                            } else {
                                XlsxCellValue::Text(cat.clone())
                            };
                        xlsx_updates.push(XlsxCellUpdate {
                            sheet_name: None,
                            col: 1,
                            row: 2 + i as u32,
                            value: val,
                        });
                    }
                }
            } else {
                let tag = if ser.is_scatter_or_bubble {
                    format!("{c_pfx}xVal")
                } else {
                    format!("{c_pfx}cat")
                };
                let write_numeric_xlsx = ser.is_scatter_or_bubble && all_numeric;
                let lit = if write_numeric_xlsx {
                    let nums: Vec<f64> = cats
                        .iter()
                        .filter_map(|c| trim_ascii(c).parse::<f64>().ok())
                        .collect();
                    build_num_lit_xml(c_pfx, None, &nums)
                } else {
                    build_str_lit_xml(c_pfx, cats)
                };
                let insert_pos = ser
                    .val_span
                    .map(|s| s.start)
                    .unwrap_or_else(|| ser.span.end.saturating_sub(format!("</{c_pfx}ser>").len()));
                pending_inserts
                    .entry(insert_pos)
                    .or_default()
                    .push_str(&format!("<{tag}>{lit}</{tag}>"));
                if !recorded_xlsx_cats && target.embedded_xlsx.is_some() {
                    recorded_xlsx_cats = true;
                    for (i, cat) in cats.iter().enumerate() {
                        let val =
                            if write_numeric_xlsx && let Ok(num) = trim_ascii(cat).parse::<f64>() {
                                XlsxCellValue::Number(num)
                            } else {
                                XlsxCellValue::Text(cat.clone())
                            };
                        xlsx_updates.push(XlsxCellUpdate {
                            sheet_name: None,
                            col: 1,
                            row: 2 + i as u32,
                            value: val,
                        });
                    }
                }
            }
        }
    }

    // 4. Update numeric values (--values)
    if let Some(ref vals) = spec.values
        && let Some(target_ser) = target_ser
    {
        values_count = Some(vals.len());
        if let Some(ref cache) = target_ser.val_cache {
            if cache.kind == "numLit" || cache.kind == "strLit" {
                patches.replace(
                    cache.container_span,
                    build_num_lit_xml(c_pfx, cache.format_code_xml.as_deref(), vals),
                );
            } else {
                if let (Some(f), Some(f_sp)) = (&cache.formula, cache.formula_span) {
                    if let Some(rng) = parse_excel_formula(f) {
                        if let Some(resized) = rng.resized_formula(vals.len()) {
                            patches.replace(
                                f_sp,
                                format!("<{c_pfx}f>{}</{c_pfx}f>", escape_xml_text(&resized)),
                            );
                        }
                    }
                }
                let nc_xml = build_num_cache_xml(c_pfx, cache.format_code_xml.as_deref(), vals);
                replace_cache_in_ref(&mut patches, c_pfx, cache, nc_xml);
            }

            if target.embedded_xlsx.is_some() {
                if let Some(rng) = cache.formula.as_deref().and_then(parse_excel_formula) {
                    for ((col, row), &val) in rng.cell_coords(vals.len()).into_iter().zip(vals) {
                        xlsx_updates.push(XlsxCellUpdate {
                            sheet_name: rng.sheet_name.clone(),
                            col,
                            row,
                            value: XlsxCellValue::Number(val),
                        });
                    }
                } else {
                    for (i, &val) in vals.iter().enumerate() {
                        xlsx_updates.push(XlsxCellUpdate {
                            sheet_name: None,
                            col: 2 + series_idx as u32,
                            row: 2 + i as u32,
                            value: XlsxCellValue::Number(val),
                        });
                    }
                }
            }
        } else if let Some(val_sp) = target_ser.val_span {
            let tag = target_ser.val_tag_name.clone().unwrap_or_else(|| {
                if target_ser.is_scatter_or_bubble {
                    format!("{c_pfx}yVal")
                } else {
                    format!("{c_pfx}val")
                }
            });
            let lit = build_num_lit_xml(c_pfx, None, vals);
            patches.replace(val_sp, format!("<{tag}>{lit}</{tag}>"));
            if target.embedded_xlsx.is_some() {
                for (i, &val) in vals.iter().enumerate() {
                    xlsx_updates.push(XlsxCellUpdate {
                        sheet_name: None,
                        col: 2 + series_idx as u32,
                        row: 2 + i as u32,
                        value: XlsxCellValue::Number(val),
                    });
                }
            }
        } else {
            let tag = if target_ser.is_scatter_or_bubble {
                format!("{c_pfx}yVal")
            } else {
                format!("{c_pfx}val")
            };
            let lit = build_num_lit_xml(c_pfx, None, vals);
            let close_len = format!("</{c_pfx}ser>").len();
            let insert_pos = target_ser
                .cat_span
                .map(|s| s.end)
                .unwrap_or_else(|| target_ser.span.end.saturating_sub(close_len));
            pending_inserts
                .entry(insert_pos)
                .or_default()
                .push_str(&format!("<{tag}>{lit}</{tag}>"));
            if target.embedded_xlsx.is_some() {
                for (i, &val) in vals.iter().enumerate() {
                    xlsx_updates.push(XlsxCellUpdate {
                        sheet_name: None,
                        col: 2 + series_idx as u32,
                        row: 2 + i as u32,
                        value: XlsxCellValue::Number(val),
                    });
                }
            }
        }
    }

    for (pos, xml) in pending_inserts {
        patches.insert_at(pos, xml);
    }
    let mut updated_chart_xml = patches.apply(&chart_xml)?;
    if need_a_xmlns && !parsed.has_a_xmlns {
        updated_chart_xml = ensure_drawingml_a_xmlns(updated_chart_xml, a_pfx)?;
    }
    verify_well_formed_xml(&updated_chart_xml)?;
    pkg.set_part_string(&target.part_path, &updated_chart_xml);

    let mut xlsx_sheet_path = None;
    let mut xlsx_cells_updated = 0usize;
    if let Some(ref xlsx_path) = target.embedded_xlsx {
        if !xlsx_updates.is_empty() && pkg.has_part(xlsx_path) {
            let raw_xlsx = pkg.read_part_bytes(xlsx_path)?;
            let mut xlsx_pkg = open_xlsx(&raw_xlsx)?;

            // Group updates by resolved worksheet path.
            let mut by_sheet: BTreeMap<String, Vec<XlsxCellUpdate>> = BTreeMap::new();
            for upd in xlsx_updates {
                let sheet_part =
                    resolve_sheet_path_for_name(xlsx_pkg.as_ref(), upd.sheet_name.as_deref())?;
                by_sheet.entry(sheet_part).or_default().push(upd);
            }
            for (sheet_part, cell_upds) in by_sheet {
                let sheet_xml = xlsx_pkg.read_part_string(&sheet_part)?;
                let (new_sheet_xml, cnt) = update_xlsx_worksheet_cells(&sheet_xml, &cell_upds)?;
                xlsx_pkg.set_part_string(&sheet_part, &new_sheet_xml);
                if xlsx_sheet_path.is_none() {
                    xlsx_sheet_path = Some(sheet_part);
                }
                xlsx_cells_updated += cnt;
            }

            let new_xlsx_bytes = xlsx_pkg.into_bytes()?;
            pkg.set_part_bytes(xlsx_path, new_xlsx_bytes);
        }
    }

    Ok(ChartUpdateReport {
        chart_index: target.chart_index,
        part_path: target.part_path,
        series_index: series_idx,
        title_updated,
        series_name_updated,
        values_count,
        categories_count,
        embedded_xlsx_path: target.embedded_xlsx,
        xlsx_sheet_path,
        xlsx_cells_updated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MemDocx {
        parts: BTreeMap<String, Vec<u8>>,
    }

    impl MemDocx {
        fn new() -> Self {
            Self {
                parts: BTreeMap::new(),
            }
        }

        fn insert_str(&mut self, name: &str, s: &str) {
            self.parts.insert(name.to_string(), s.as_bytes().to_vec());
        }
    }

    impl MergePackageRead for MemDocx {
        fn has_part(&self, name: &str) -> bool {
            self.parts.contains_key(name)
        }

        fn part_names(&self) -> Vec<String> {
            self.parts.keys().cloned().collect()
        }

        fn read_part_string(&self, name: &str) -> Result<String, ReviewError> {
            let b = self
                .parts
                .get(name)
                .ok_or_else(|| ReviewError::Edit(format!("missing part {name}")))?;
            std::str::from_utf8(b)
                .map(str::to_string)
                .map_err(|e| ReviewError::Xml(e.to_string()))
        }

        fn read_part_bytes(&self, name: &str) -> Result<Vec<u8>, ReviewError> {
            self.parts
                .get(name)
                .cloned()
                .ok_or_else(|| ReviewError::Edit(format!("missing part {name}")))
        }
    }

    impl MergePackageWrite for MemDocx {
        fn set_part_string(&mut self, name: &str, content: &str) {
            self.parts
                .insert(name.to_string(), content.as_bytes().to_vec());
        }

        fn set_part_bytes(&mut self, name: &str, data: Vec<u8>) {
            self.parts.insert(name.to_string(), data);
        }
    }

    struct MemXlsx {
        parts: BTreeMap<String, String>,
    }

    impl MemXlsx {
        fn encode(&self) -> Vec<u8> {
            let mut out = String::new();
            for (k, v) in &self.parts {
                out.push_str("===PART:");
                out.push_str(k);
                out.push_str("===\n");
                out.push_str(v);
                out.push_str("\n===END===\n");
            }
            out.into_bytes()
        }

        fn decode(bytes: &[u8]) -> Result<Self, ReviewError> {
            let text = std::str::from_utf8(bytes).map_err(|e| ReviewError::Xml(e.to_string()))?;
            let mut parts = BTreeMap::new();
            let mut rest = text;
            while let Some(pos) = rest.find("===PART:") {
                let after = &rest[pos + 8..];
                let end_name = after.find("===\n").ok_or_else(|| {
                    ReviewError::Edit("malformed test xlsx part header".to_string())
                })?;
                let name = after[..end_name].to_string();
                let body_start = &after[end_name + 4..];
                let end_body = body_start.find("\n===END===\n").ok_or_else(|| {
                    ReviewError::Edit("malformed test xlsx part footer".to_string())
                })?;
                parts.insert(name, body_start[..end_body].to_string());
                rest = &body_start[end_body + 11..];
            }
            Ok(Self { parts })
        }
    }

    impl NestedXlsxPackage for MemXlsx {
        fn has_part(&self, name: &str) -> bool {
            self.parts.contains_key(name)
        }

        fn part_names(&self) -> Vec<String> {
            self.parts.keys().cloned().collect()
        }

        fn read_part_string(&self, name: &str) -> Result<String, ReviewError> {
            self.parts
                .get(name)
                .cloned()
                .ok_or_else(|| ReviewError::Edit(format!("missing xlsx part {name}")))
        }

        fn set_part_string(&mut self, name: &str, content: &str) {
            self.parts.insert(name.to_string(), content.to_string());
        }

        fn into_bytes(self: Box<Self>) -> Result<Vec<u8>, ReviewError> {
            Ok(self.encode())
        }
    }

    fn seed_chart_pkg() -> MemDocx {
        let mut pkg = MemDocx::new();
        pkg.insert_str(
            "word/document.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">"#,
                r#"<w:body>"#,
                r#"<w:p><w:r><w:t>Intro</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:drawing><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart r:id="rId7"/></a:graphicData></a:graphic></w:drawing></w:r></w:p>"#,
                r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>"#,
                r#"</w:body></w:document>"#,
            ),
        );
        pkg.insert_str(
            "word/_rels/document.xml.rels",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rId7" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart" Target="charts/chart1.xml"/>"#,
                r#"</Relationships>"#,
            ),
        );
        pkg.insert_str(
            "word/charts/_rels/chart1.xml.rels",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/package" Target="../embeddings/Microsoft_Excel_Worksheet1.xlsx"/>"#,
                r#"</Relationships>"#,
            ),
        );
        pkg.insert_str(
            "word/charts/chart1.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
                r#"<c:chart>"#,
                r#"<c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/><a:p><a:pPr><a:defRPr/></a:pPr><a:r><a:rPr lang="en-US"/><a:t>Old Title</a:t></a:r></a:p></c:rich></c:tx><c:overlay val="0"/></c:title>"#,
                r#"<c:autoTitleDeleted val="1"/>"#,
                r#"<c:plotArea><c:layout/>"#,
                r#"<c:barChart><c:barDir val="col"/><c:grouping val="clustered"/>"#,
                r#"<c:ser><c:idx val="0"/><c:order val="0"/>"#,
                r#"<c:tx><c:strRef><c:f>DataSheet!$B$1</c:f><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>Baseline</c:v></c:pt></c:strCache></c:strRef></c:tx>"#,
                r#"<c:cat><c:strRef><c:f>DataSheet!$A$2:$A$4</c:f><c:strCache><c:ptCount val="3"/><c:pt idx="0"><c:v>2000</c:v></c:pt><c:pt idx="1"><c:v>2010</c:v></c:pt><c:pt idx="2"><c:v>2020</c:v></c:pt></c:strCache></c:strRef></c:cat>"#,
                r#"<c:val><c:numRef><c:f>DataSheet!$B$2:$B$4</c:f><c:numCache><c:formatCode>0.0</c:formatCode><c:ptCount val="3"/><c:pt idx="0"><c:v>1.1</c:v></c:pt><c:pt idx="1"><c:v>2.2</c:v></c:pt><c:pt idx="2"><c:v>3.3</c:v></c:pt></c:numCache></c:numRef></c:val>"#,
                r#"</c:ser>"#,
                r#"</c:barChart>"#,
                r#"<c:catAx><c:axId val="1"/><c:axPos val="b"/><c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Decade</a:t></a:r></a:p></c:rich></c:tx></c:title></c:catAx>"#,
                r#"<c:valAx><c:axId val="2"/><c:axPos val="l"/><c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Index</a:t></a:r></a:p></c:rich></c:tx></c:title></c:valAx>"#,
                r#"</c:plotArea>"#,
                r#"</c:chart>"#,
                r#"<c:externalData r:id="rId1"><c:autoUpdate val="0"/></c:externalData>"#,
                r#"</c:chartSpace>"#,
            ),
        );

        let mut xlsx_parts = BTreeMap::new();
        xlsx_parts.insert(
            "xl/workbook.xml".to_string(),
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
                r#"<sheets><sheet name="DataSheet" sheetId="1" r:id="rId1"/></sheets>"#,
                r#"</workbook>"#,
            )
            .to_string(),
        );
        xlsx_parts.insert(
            "xl/_rels/workbook.xml.rels".to_string(),
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
                r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>"#,
                r#"</Relationships>"#,
            )
            .to_string(),
        );
        xlsx_parts.insert(
            "xl/worksheets/sheet1.xml".to_string(),
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">"#,
                r#"<sheetData>"#,
                r#"<row r="1"><c r="B1" s="2" t="s"><v>0</v></c></row>"#,
                r#"<row r="2"><c r="A2" t="s"><v>1</v></c><c r="B2" s="3"><v>1.1</v></c></row>"#,
                r#"<row r="3"><c r="A3" t="s"><v>2</v></c><c r="B3" s="3"><v>2.2</v></c></row>"#,
                r#"<row r="4"><c r="A4" t="s"><v>3</v></c><c r="B4" s="3"><v>3.3</v></c></row>"#,
                r#"</sheetData>"#,
                r#"</worksheet>"#,
            )
            .to_string(),
        );
        pkg.set_part_bytes(
            "word/embeddings/Microsoft_Excel_Worksheet1.xlsx",
            MemXlsx { parts: xlsx_parts }.encode(),
        );
        pkg
    }

    #[test]
    fn list_inspect_and_update_data_resizes_caches_formulas_and_syncs_xlsx() {
        let mut pkg = seed_chart_pkg();

        let listed = list_charts(&pkg).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].chart_index, 0);
        assert_eq!(listed[0].part_path, "word/charts/chart1.xml");
        assert_eq!(listed[0].para_index, Some(1));
        assert_eq!(listed[0].chart_type, "barChart");
        assert_eq!(listed[0].title.as_deref(), Some("Old Title"));
        assert_eq!(listed[0].series_count, 1);
        assert_eq!(
            listed[0].embedded_xlsx.as_deref(),
            Some("word/embeddings/Microsoft_Excel_Worksheet1.xlsx")
        );

        let inspected = inspect_chart(&pkg, "0").unwrap();
        assert_eq!(inspected.axes.len(), 2);
        assert_eq!(inspected.axes[0].title.as_deref(), Some("Decade"));
        assert_eq!(inspected.axes[1].title.as_deref(), Some("Index"));
        assert_eq!(inspected.series[0].name.as_deref(), Some("Baseline"));
        assert_eq!(inspected.series[0].categories, vec!["2000", "2010", "2020"]);
        assert_eq!(inspected.series[0].values, vec![1.1, 2.2, 3.3]);

        let report = update_chart_data(
            &mut pkg,
            "0",
            &ChartUpdateSpec {
                title: Some("Benchmark Trend".to_string()),
                series: Some(0),
                series_name: Some("Ensemble A".to_string()),
                categories: Some(vec![
                    "2000".to_string(),
                    "2010".to_string(),
                    "2020".to_string(),
                    "2030".to_string(),
                ]),
                values: Some(vec![1.5, 2.5, 3.5, 4.75]),
            },
            |bytes| Ok(Box::new(MemXlsx::decode(bytes)?)),
        )
        .unwrap();

        assert!(report.title_updated);
        assert!(report.series_name_updated);
        assert_eq!(report.values_count, Some(4));
        assert_eq!(report.categories_count, Some(4));
        assert_eq!(
            report.xlsx_sheet_path.as_deref(),
            Some("xl/worksheets/sheet1.xml")
        );
        assert_eq!(report.xlsx_cells_updated, 9);

        let after = inspect_chart(&pkg, "word/charts/chart1.xml").unwrap();
        assert_eq!(after.title.as_deref(), Some("Benchmark Trend"));
        assert_eq!(after.series[0].name.as_deref(), Some("Ensemble A"));
        assert_eq!(
            after.series[0].categories,
            vec!["2000", "2010", "2020", "2030"]
        );
        assert_eq!(
            after.series[0].categories_formula.as_deref(),
            Some("DataSheet!$A$2:$A$5")
        );
        assert_eq!(after.series[0].values, vec![1.5, 2.5, 3.5, 4.75]);
        assert_eq!(
            after.series[0].values_formula.as_deref(),
            Some("DataSheet!$B$2:$B$5")
        );

        let updated_chart_xml = pkg.read_part_string("word/charts/chart1.xml").unwrap();
        assert!(updated_chart_xml.contains(r#"<c:formatCode>0.0</c:formatCode>"#));
        assert!(updated_chart_xml.contains(r#"<c:autoTitleDeleted val="0"/>"#));
        assert!(updated_chart_xml.contains(r#"<a:pPr><a:defRPr/></a:pPr>"#));

        let xlsx_bytes = pkg
            .read_part_bytes("word/embeddings/Microsoft_Excel_Worksheet1.xlsx")
            .unwrap();
        let xlsx = MemXlsx::decode(&xlsx_bytes).unwrap();
        let sheet1 = xlsx.read_part_string("xl/worksheets/sheet1.xml").unwrap();
        assert!(sheet1.contains(r#"<c r="B1" s="2" t="inlineStr"><is><t>Ensemble A</t></is></c>"#));
        assert!(sheet1.contains(r#"<c r="A5" t="inlineStr"><is><t>2030</t></is></c>"#));
        assert!(sheet1.contains(r#"<c r="B5"><v>4.75</v></c>"#));
        assert!(sheet1.contains(r#"<c r="B2" s="3"><v>1.5</v></c>"#));
    }

    #[test]
    fn scatter_chart_missing_title_and_invalid_values_work() {
        let mut pkg = MemDocx::new();
        pkg.insert_str(
            "word/charts/chart2.xml",
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
                r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart">"#,
                r#"<c:chart><c:plotArea>"#,
                r#"<c:scatterChart><c:ser><c:idx val="0"/><c:order val="0"/>"#,
                r#"<c:xVal><c:numRef><c:numCache><c:ptCount val="2"/><c:pt idx="0"><c:v>1</c:v></c:pt><c:pt idx="1"><c:v>2</c:v></c:pt></c:numCache></c:numRef></c:xVal>"#,
                r#"<c:yVal><c:numRef><c:numCache><c:ptCount val="2"/><c:pt idx="0"><c:v>10</c:v></c:pt><c:pt idx="1"><c:v>20</c:v></c:pt></c:numCache></c:numRef></c:yVal>"#,
                r#"</c:ser></c:scatterChart>"#,
                r#"</c:plotArea></c:chart></c:chartSpace>"#,
            ),
        );

        let err = update_chart_data(
            &mut pkg,
            "0",
            &ChartUpdateSpec {
                values: Some(vec![f64::NAN]),
                ..Default::default()
            },
            |_| unreachable!(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("non-finite"));

        let rep = update_chart_data(
            &mut pkg,
            "0",
            &ChartUpdateSpec {
                title: Some("Scatter Fit".to_string()),
                series_name: Some("Obs".to_string()),
                categories: Some(vec!["X1".to_string(), "X2".to_string()]),
                values: Some(vec![12.5, 25.0]),
                ..Default::default()
            },
            |_| unreachable!(),
        )
        .unwrap();
        assert!(rep.title_updated);
        assert!(rep.series_name_updated);

        let info = inspect_chart(&pkg, "0").unwrap();
        assert_eq!(info.chart_type, "scatterChart");
        assert_eq!(info.title.as_deref(), Some("Scatter Fit"));
        assert_eq!(info.series[0].name.as_deref(), Some("Obs"));
        assert_eq!(info.series[0].categories, vec!["X1", "X2"]);
        assert_eq!(info.series[0].values, vec![12.5, 25.0]);
        let xml = pkg.read_part_string("word/charts/chart2.xml").unwrap();
        assert!(xml.contains("xmlns:a="));
        assert!(xml.contains("<c:strRef>"));
    }
}
