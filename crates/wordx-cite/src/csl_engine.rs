use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wordx_span::xml_local_name;

use crate::CiteError;
use crate::bib_sync::{PreviewCiteStyle, strip_csl_inline_html};
use crate::csl_styles::infer_preview_style;
use crate::zotero_db::{discover_zotero_styles_dir, parse_zotero_firstname_suffix};

const MAX_MACRO_DEPTH: usize = 32;
const MAX_PARENT_DEPTH: usize = 4;

// ---------------------------------------------------------------------------
// Public AST & Configuration Types
// ---------------------------------------------------------------------------

/// CSL `<style class="...">` classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CslStyleClass {
    #[default]
    InText,
    Note,
}

/// CSL `demote-non-dropping-particle` behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DemoteNonDroppingParticle {
    Never,
    SortOnly,
    #[default]
    DisplayAndSort,
}

/// CSL `page-range-format` behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PageRangeFormat {
    Chicago,
    Chicago15,
    Chicago16,
    Expanded,
    Minimal,
    MinimalTwo,
}

/// CSL `<citation collapse="...">` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CollapseMode {
    CitationNumber,
    Year,
    YearSuffix,
    YearSuffixRanged,
}

/// CSL `text-case` transformation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextCase {
    Lowercase,
    Uppercase,
    CapitalizeFirst,
    CapitalizeAll,
    Sentence,
    Title,
}

/// CSL `<if match="...">` combinator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MatchMode {
    #[default]
    All,
    Any,
    None,
}

/// Inheritable CSL formatting & punctuation attributes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CslFormatting {
    pub prefix: Option<String>,
    pub suffix: Option<String>,
    pub delimiter: Option<String>,
    pub font_style: Option<String>,
    pub font_weight: Option<String>,
    pub font_variant: Option<String>,
    pub vertical_align: Option<String>,
    pub text_decoration: Option<String>,
    pub display: Option<String>,
}

/// Inheritable name / et-al / bibliography options across `<style>`, `<citation>`, `<bibliography>`, and `<names>`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CslInheritableOptions {
    pub et_al_min: Option<usize>,
    pub et_al_use_first: Option<usize>,
    pub et_al_subsequent_min: Option<usize>,
    pub et_al_subsequent_use_first: Option<usize>,
    pub et_al_use_last: Option<bool>,
    pub and: Option<String>,
    pub name_form: Option<String>,
    pub name_as_sort_order: Option<String>,
    pub sort_separator: Option<String>,
    pub initialize: Option<bool>,
    pub initialize_with: Option<String>,
    pub names_delimiter: Option<String>,
    pub name_delimiter: Option<String>,
    pub delimiter_precedes_last: Option<String>,
    pub delimiter_precedes_et_al: Option<String>,
}

impl CslInheritableOptions {
    fn merged_over(&self, base: &Self) -> Self {
        Self {
            et_al_min: self.et_al_min.or(base.et_al_min),
            et_al_use_first: self.et_al_use_first.or(base.et_al_use_first),
            et_al_subsequent_min: self.et_al_subsequent_min.or(base.et_al_subsequent_min),
            et_al_subsequent_use_first: self
                .et_al_subsequent_use_first
                .or(base.et_al_subsequent_use_first),
            et_al_use_last: self.et_al_use_last.or(base.et_al_use_last),
            and: self.and.clone().or_else(|| base.and.clone()),
            name_form: self.name_form.clone().or_else(|| base.name_form.clone()),
            name_as_sort_order: self
                .name_as_sort_order
                .clone()
                .or_else(|| base.name_as_sort_order.clone()),
            sort_separator: self
                .sort_separator
                .clone()
                .or_else(|| base.sort_separator.clone()),
            initialize: self.initialize.or(base.initialize),
            initialize_with: self
                .initialize_with
                .clone()
                .or_else(|| base.initialize_with.clone()),
            names_delimiter: self
                .names_delimiter
                .clone()
                .or_else(|| base.names_delimiter.clone()),
            name_delimiter: self
                .name_delimiter
                .clone()
                .or_else(|| base.name_delimiter.clone()),
            delimiter_precedes_last: self
                .delimiter_precedes_last
                .clone()
                .or_else(|| base.delimiter_precedes_last.clone()),
            delimiter_precedes_et_al: self
                .delimiter_precedes_et_al
                .clone()
                .or_else(|| base.delimiter_precedes_et_al.clone()),
        }
    }
}

/// Term value supporting singular and plural variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CslTermEntry {
    pub single: String,
    pub multiple: String,
}

impl CslTermEntry {
    fn new(single: &str, multiple: &str) -> Self {
        Self {
            single: single.to_string(),
            multiple: multiple.to_string(),
        }
    }
    fn same(val: &str) -> Self {
        Self::new(val, val)
    }
}

/// Locale `<date>` format definition.
#[derive(Debug, Clone, Default)]
pub struct CslLocaleDateDef {
    pub form: String,
    pub delimiter: Option<String>,
    pub parts: Vec<CslDatePart>,
}

/// Parsed `<locale>` overrides.
#[derive(Debug, Clone, Default)]
pub struct CslLocaleDef {
    pub lang: Option<String>,
    pub punctuation_in_quote: Option<bool>,
    pub limit_day_ordinals_to_day_1: Option<bool>,
    /// Key: `(name, form)` where `form` is `"long"`, `"short"`, `"verb"`, `"verb-short"`, `"symbol"`.
    pub terms: HashMap<(String, String), CslTermEntry>,
    pub dates: HashMap<String, CslLocaleDateDef>,
}

/// `<sort><key .../></sort>` entry.
#[derive(Debug, Clone, Default)]
pub struct CslSortKey {
    pub variable: Option<String>,
    pub macro_name: Option<String>,
    pub descending: bool,
    pub names_min: Option<usize>,
    pub names_use_first: Option<usize>,
    pub names_use_last: Option<bool>,
}

/// `<layout>` block inside `<citation>` or `<bibliography>`.
#[derive(Debug, Clone, Default)]
pub struct CslLayout {
    pub locale: Option<String>,
    pub formatting: CslFormatting,
    pub nodes: Vec<CslNode>,
}

/// `<citation>` section.
#[derive(Debug, Clone, Default)]
pub struct CslCitationSection {
    pub inheritable: CslInheritableOptions,
    pub collapse: Option<CollapseMode>,
    pub cite_group_delimiter: Option<String>,
    pub after_collapse_delimiter: Option<String>,
    pub year_suffix_delimiter: Option<String>,
    pub disambiguate_add_year_suffix: bool,
    pub disambiguate_add_names: bool,
    pub disambiguate_add_givenname: bool,
    pub near_note_distance: usize,
    pub sort_keys: Vec<CslSortKey>,
    pub layouts: Vec<CslLayout>,
}

/// `<bibliography>` section.
#[derive(Debug, Clone, Default)]
pub struct CslBibliographySection {
    pub inheritable: CslInheritableOptions,
    pub hanging_indent: bool,
    pub second_field_align: Option<String>,
    pub subsequent_author_substitute: Option<String>,
    pub subsequent_author_substitute_rule: String,
    pub sort_keys: Vec<CslSortKey>,
    pub layouts: Vec<CslLayout>,
}

/// Source for `<text>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CslTextSource {
    Variable(String),
    Macro(String),
    Term(String),
    Value(String),
}

/// `<text .../>` node.
#[derive(Debug, Clone)]
pub struct CslText {
    pub source: CslTextSource,
    pub form: Option<String>,
    pub plural: Option<bool>,
    pub strip_periods: bool,
    pub quotes: bool,
    pub text_case: Option<TextCase>,
    pub formatting: CslFormatting,
}

/// `<group ...>...</group>` node.
#[derive(Debug, Clone)]
pub struct CslGroup {
    pub formatting: CslFormatting,
    pub children: Vec<CslNode>,
}

/// `<name-part name="family|given" .../>` child of `<name>`.
#[derive(Debug, Clone)]
pub struct CslNamePart {
    pub name: String,
    pub text_case: Option<TextCase>,
    pub formatting: CslFormatting,
}

/// `<name ...>` child of `<names>`.
#[derive(Debug, Clone, Default)]
pub struct CslName {
    pub inheritable: CslInheritableOptions,
    pub formatting: CslFormatting,
    pub name_parts: Vec<CslNamePart>,
}

/// `<et-al .../>` child of `<names>`.
#[derive(Debug, Clone, Default)]
pub struct CslEtAl {
    pub term: Option<String>,
    pub formatting: CslFormatting,
}

/// `<label .../>` node or child of `<names>`.
#[derive(Debug, Clone, Default)]
pub struct CslLabel {
    pub variable: Option<String>,
    pub form: Option<String>,
    pub plural: Option<String>,
    pub strip_periods: bool,
    pub text_case: Option<TextCase>,
    pub formatting: CslFormatting,
}

/// Ordering child inside `<names>` (`<name>`, `<et-al>`, `<label>`).
#[derive(Debug, Clone)]
pub enum CslNamesChild {
    Name(Box<CslName>),
    EtAl(CslEtAl),
    Label(CslLabel),
}

/// `<names ...>` node.
#[derive(Debug, Clone, Default)]
pub struct CslNames {
    pub variables: Vec<String>,
    pub formatting: CslFormatting,
    pub children: Vec<CslNamesChild>,
    pub substitute: Vec<CslNode>,
}

/// `<date-part .../>` child of `<date>`.
#[derive(Debug, Clone, Default)]
pub struct CslDatePart {
    pub name: String,
    pub form: Option<String>,
    pub range_delimiter: Option<String>,
    pub strip_periods: bool,
    pub text_case: Option<TextCase>,
    pub formatting: CslFormatting,
}

/// `<date ...>` node.
#[derive(Debug, Clone, Default)]
pub struct CslDate {
    pub variable: String,
    pub form: Option<String>,
    pub date_parts: Option<String>,
    pub text_case: Option<TextCase>,
    pub formatting: CslFormatting,
    pub parts: Vec<CslDatePart>,
}

/// `<number .../>` node.
#[derive(Debug, Clone, Default)]
pub struct CslNumber {
    pub variable: String,
    pub form: String,
    pub text_case: Option<TextCase>,
    pub formatting: CslFormatting,
}

/// Condition set for `<if>` and `<else-if>`.
#[derive(Debug, Clone, Default)]
pub struct CslCondition {
    pub match_mode: MatchMode,
    pub types: Vec<String>,
    pub variables: Vec<String>,
    pub is_numeric: Vec<String>,
    pub is_uncertain_date: Vec<String>,
    pub positions: Vec<String>,
    pub locators: Vec<String>,
    pub disambiguate: Option<bool>,
}

/// Branch inside `<choose>`.
#[derive(Debug, Clone)]
pub struct CslChooseBranch {
    pub condition: Option<CslCondition>,
    pub children: Vec<CslNode>,
}

/// CSL AST rendering node.
#[derive(Debug, Clone)]
pub enum CslNode {
    Text(CslText),
    Group(CslGroup),
    Names(CslNames),
    Date(CslDate),
    Number(CslNumber),
    Label(CslLabel),
    Choose(Vec<CslChooseBranch>),
}

/// Compiled CSL 1.0.2 stylesheet ready for offline citation and bibliography rendering.
#[derive(Debug, Clone)]
pub struct CompiledCslStyle {
    pub id: String,
    pub title: String,
    pub slug: String,
    pub citation_format_hint: Option<String>,
    pub style_class: CslStyleClass,
    pub default_locale: Option<String>,
    pub demote_non_dropping_particle: DemoteNonDroppingParticle,
    pub page_range_format: Option<PageRangeFormat>,
    pub initialize_with_hyphen: bool,
    pub inheritable: CslInheritableOptions,
    pub locales: Vec<CslLocaleDef>,
    pub macros: HashMap<String, Vec<CslNode>>,
    pub citation: CslCitationSection,
    pub bibliography: Option<CslBibliographySection>,
    pub independent_parent: Option<String>,
    pub parse_warnings: Vec<String>,
}

/// Input citation field passed to [`CompiledCslStyle::render_document`].
#[derive(Debug, Clone)]
pub struct CslCitationInput {
    pub items: Vec<Value>,
    pub note_index: u64,
}

/// Rendered citation label + superscript metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CslRenderedCitation {
    pub html: String,
    pub superscript: bool,
}

/// Full rendered result for all citations and bibliography entries in a document.
#[derive(Debug, Clone, Default)]
pub struct CslRenderedDocument {
    pub citations: Vec<CslRenderedCitation>,
    pub bibliography: Vec<String>,
    pub unique_references: usize,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// CSL Parser Implementation
// ---------------------------------------------------------------------------

fn attr_str(a: &quick_xml::events::attributes::Attribute<'_>) -> Option<String> {
    a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
        .ok()
        .map(|s| s.into_owned())
}

fn slug_from_uri_or_path(uri: &str, path: Option<&Path>) -> String {
    crate::csl_styles::slug_from_id_or_path(uri, path)
}

fn parse_bool_attr(val: &str) -> Option<bool> {
    match val.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

fn parse_text_case(val: &str) -> Option<TextCase> {
    match val.trim().to_ascii_lowercase().as_str() {
        "lowercase" => Some(TextCase::Lowercase),
        "uppercase" => Some(TextCase::Uppercase),
        "capitalize-first" => Some(TextCase::CapitalizeFirst),
        "capitalize-all" => Some(TextCase::CapitalizeAll),
        "sentence" => Some(TextCase::Sentence),
        "title" => Some(TextCase::Title),
        _ => None,
    }
}

fn parse_page_range_format(val: &str) -> Option<PageRangeFormat> {
    match val.trim().to_ascii_lowercase().as_str() {
        "chicago" => Some(PageRangeFormat::Chicago),
        "chicago-15" => Some(PageRangeFormat::Chicago15),
        "chicago-16" => Some(PageRangeFormat::Chicago16),
        "expanded" => Some(PageRangeFormat::Expanded),
        "minimal" => Some(PageRangeFormat::Minimal),
        "minimal-two" => Some(PageRangeFormat::MinimalTwo),
        _ => None,
    }
}

fn parse_collapse_mode(val: &str) -> Option<CollapseMode> {
    match val.trim().to_ascii_lowercase().as_str() {
        "citation-number" => Some(CollapseMode::CitationNumber),
        "year" => Some(CollapseMode::Year),
        "year-suffix" => Some(CollapseMode::YearSuffix),
        "year-suffix-ranged" => Some(CollapseMode::YearSuffixRanged),
        _ => None,
    }
}

fn try_parse_formatting_attr(key: &str, val: String, fmt: &mut CslFormatting) -> bool {
    match key {
        "prefix" => fmt.prefix = Some(val),
        "suffix" => fmt.suffix = Some(val),
        "delimiter" => fmt.delimiter = Some(val),
        "font-style" => fmt.font_style = Some(val),
        "font-weight" => fmt.font_weight = Some(val),
        "font-variant" => fmt.font_variant = Some(val),
        "vertical-align" => fmt.vertical_align = Some(val),
        "text-decoration" => fmt.text_decoration = Some(val),
        "display" => fmt.display = Some(val),
        _ => return false,
    }
    true
}

fn try_parse_inheritable_attr(
    key: &str,
    val: String,
    inh: &mut CslInheritableOptions,
    warnings: &mut Vec<String>,
) -> bool {
    match key {
        "et-al-min" => match val.trim().parse::<usize>() {
            Ok(n) => inh.et_al_min = Some(n),
            Err(_) => warnings.push(format!("invalid et-al-min='{val}'")),
        },
        "et-al-use-first" => match val.trim().parse::<usize>() {
            Ok(n) => inh.et_al_use_first = Some(n),
            Err(_) => warnings.push(format!("invalid et-al-use-first='{val}'")),
        },
        "et-al-subsequent-min" => match val.trim().parse::<usize>() {
            Ok(n) => inh.et_al_subsequent_min = Some(n),
            Err(_) => warnings.push(format!("invalid et-al-subsequent-min='{val}'")),
        },
        "et-al-subsequent-use-first" => match val.trim().parse::<usize>() {
            Ok(n) => inh.et_al_subsequent_use_first = Some(n),
            Err(_) => warnings.push(format!("invalid et-al-subsequent-use-first='{val}'")),
        },
        "et-al-use-last" => inh.et_al_use_last = parse_bool_attr(&val),
        "and" => inh.and = Some(val),
        "name-form" => inh.name_form = Some(val),
        "name-as-sort-order" => inh.name_as_sort_order = Some(val),
        "sort-separator" => inh.sort_separator = Some(val),
        "initialize" => inh.initialize = parse_bool_attr(&val),
        "initialize-with" => inh.initialize_with = Some(val),
        "names-delimiter" => inh.names_delimiter = Some(val),
        "name-delimiter" => inh.name_delimiter = Some(val),
        "delimiter-precedes-last" => inh.delimiter_precedes_last = Some(val),
        "delimiter-precedes-et-al" => inh.delimiter_precedes_et_al = Some(val),
        _ => return false,
    }
    true
}

fn read_text_element(reader: &mut Reader<&[u8]>, end_tag: &str) -> Result<String, CiteError> {
    let mut text = String::new();
    let mut depth = 1usize;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(_)) => depth += 1,
            Ok(Event::Text(e)) => text.push_str(&e.xml10_content()),
            Ok(Event::GeneralRef(e)) => {
                if let Ok(decoded) = wordx_span::decode_general_ref(&e) {
                    text.push_str(&decoded);
                }
            }
            Ok(Event::CData(e)) => text.push_str(e.as_ref()),
            Ok(Event::End(e)) => {
                depth = depth.saturating_sub(1);
                if depth == 0 && xml_local_name(e.name().as_ref()) == end_tag {
                    break;
                }
            }
            Err(e) => {
                return Err(CiteError::BibParse(format!("malformed CSL XML: {e}")));
            }
            _ => {}
        }
    }
    Ok(text)
}

fn skip_element(reader: &mut Reader<&[u8]>) -> Result<(), CiteError> {
    let mut depth = 1usize;
    while depth > 0 {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(_)) => depth += 1,
            Ok(Event::End(_)) => depth -= 1,
            Err(e) => {
                return Err(CiteError::BibParse(format!("malformed CSL XML: {e}")));
            }
            _ => {}
        }
    }
    Ok(())
}

fn parse_date_part(e: &BytesStart<'_>, warnings: &mut Vec<String>) -> CslDatePart {
    let mut dp = CslDatePart::default();
    for a in e.attributes().flatten() {
        let key = xml_local_name(a.key.as_ref()).to_string();
        let Some(val) = attr_str(&a) else {
            continue;
        };
        if try_parse_formatting_attr(&key, val.clone(), &mut dp.formatting) {
            continue;
        }
        match key.as_str() {
            "name" => dp.name = val,
            "form" => dp.form = Some(val),
            "range-delimiter" => dp.range_delimiter = Some(val),
            "strip-periods" => dp.strip_periods = parse_bool_attr(&val).unwrap_or(false),
            "text-case" => dp.text_case = parse_text_case(&val),
            _ => warnings.push(format!("ignored <date-part> attribute '{key}'")),
        }
    }
    dp
}

fn parse_locale_section(
    reader: &mut Reader<&[u8]>,
    e: &BytesStart<'_>,
    warnings: &mut Vec<String>,
) -> Result<CslLocaleDef, CiteError> {
    let mut def = CslLocaleDef::default();
    for a in e.attributes().flatten() {
        let key = xml_local_name(a.key.as_ref()).to_string();
        if key == "lang" {
            def.lang = attr_str(&a).filter(|s| !s.trim().is_empty());
        }
    }

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::End(ev)) if xml_local_name(ev.name().as_ref()) == "locale" => break,
            Ok(Event::Empty(ev)) => {
                let tag = xml_local_name(ev.name().as_ref()).to_string();
                match tag.as_str() {
                    "style-options" => {
                        for a in ev.attributes().flatten() {
                            let k = xml_local_name(a.key.as_ref());
                            if let Some(v) = attr_str(&a) {
                                match k {
                                    "punctuation-in-quote" => {
                                        def.punctuation_in_quote = parse_bool_attr(&v);
                                    }
                                    "limit-day-ordinals-to-day-1" => {
                                        def.limit_day_ordinals_to_day_1 = parse_bool_attr(&v);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    "term" => {
                        let (name, form) = parse_term_attrs(&ev);
                        if !name.is_empty() {
                            def.terms.insert((name, form), CslTermEntry::same(""));
                        }
                    }
                    "terms" | "date" => {}
                    _ => warnings.push(format!("ignored empty <locale> child <{tag}>")),
                }
            }
            Ok(Event::Start(ev)) => {
                let tag = xml_local_name(ev.name().as_ref()).to_string();
                match tag.as_str() {
                    "style-options" => {
                        for a in ev.attributes().flatten() {
                            let k = xml_local_name(a.key.as_ref());
                            if let Some(v) = attr_str(&a) {
                                match k {
                                    "punctuation-in-quote" => {
                                        def.punctuation_in_quote = parse_bool_attr(&v);
                                    }
                                    "limit-day-ordinals-to-day-1" => {
                                        def.limit_day_ordinals_to_day_1 = parse_bool_attr(&v);
                                    }
                                    _ => {}
                                }
                            }
                        }
                        skip_element(reader)?;
                    }
                    "terms" => parse_terms_block(reader, &mut def, warnings)?,
                    "date" => {
                        let date_def = parse_locale_date(reader, &ev, warnings)?;
                        if !date_def.form.is_empty() {
                            def.dates.insert(date_def.form.clone(), date_def);
                        }
                    }
                    _ => {
                        warnings.push(format!("ignored <locale> child <{tag}>"));
                        skip_element(reader)?;
                    }
                }
            }
            Err(err) => return Err(CiteError::BibParse(format!("malformed CSL XML: {err}"))),
            _ => {}
        }
    }
    Ok(def)
}

fn parse_term_attrs(ev: &BytesStart<'_>) -> (String, String) {
    let mut name = String::new();
    let mut form = "long".to_string();
    for a in ev.attributes().flatten() {
        let k = xml_local_name(a.key.as_ref());
        if let Some(v) = attr_str(&a) {
            match k {
                "name" => name = v,
                "form" => form = v,
                _ => {}
            }
        }
    }
    (name, form)
}

fn parse_terms_block(
    reader: &mut Reader<&[u8]>,
    def: &mut CslLocaleDef,
    warnings: &mut Vec<String>,
) -> Result<(), CiteError> {
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::End(ev)) if xml_local_name(ev.name().as_ref()) == "terms" => break,
            Ok(Event::Empty(ev)) if xml_local_name(ev.name().as_ref()) == "term" => {
                let (name, form) = parse_term_attrs(&ev);
                if !name.is_empty() {
                    def.terms.insert((name, form), CslTermEntry::same(""));
                }
            }
            Ok(Event::Start(ev)) if xml_local_name(ev.name().as_ref()) == "term" => {
                let (name, form) = parse_term_attrs(&ev);
                let mut single = None;
                let mut multiple = None;
                let mut direct = String::new();
                loop {
                    match reader.read_event() {
                        Ok(Event::Eof) => break,
                        Ok(Event::End(end)) if xml_local_name(end.name().as_ref()) == "term" => {
                            break;
                        }
                        Ok(Event::Start(sub)) => {
                            let st = xml_local_name(sub.name().as_ref()).to_string();
                            match st.as_str() {
                                "single" => single = Some(read_text_element(reader, "single")?),
                                "multiple" => {
                                    multiple = Some(read_text_element(reader, "multiple")?)
                                }
                                _ => skip_element(reader)?,
                            }
                        }
                        Ok(Event::Empty(sub)) => {
                            let sub_name = sub.name();
                            let st = xml_local_name(sub_name.as_ref());
                            if st == "single" {
                                single = Some(String::new());
                            } else if st == "multiple" {
                                multiple = Some(String::new());
                            }
                        }
                        Ok(Event::Text(t)) => direct.push_str(&t.xml10_content()),
                        Ok(Event::GeneralRef(g)) => {
                            if let Ok(decoded) = wordx_span::decode_general_ref(&g) {
                                direct.push_str(&decoded);
                            }
                        }
                        Err(err) => {
                            return Err(CiteError::BibParse(format!("malformed CSL XML: {err}")));
                        }
                        _ => {}
                    }
                }
                if !name.is_empty() {
                    let entry = if single.is_some() || multiple.is_some() {
                        let s = single.unwrap_or_default();
                        let m = multiple.unwrap_or_else(|| s.clone());
                        CslTermEntry {
                            single: s,
                            multiple: m,
                        }
                    } else {
                        CslTermEntry::same(&direct)
                    };
                    def.terms.insert((name, form), entry);
                }
            }
            Ok(Event::Start(ev)) => {
                let tag = xml_local_name(ev.name().as_ref()).to_string();
                warnings.push(format!("ignored <terms> child <{tag}>"));
                skip_element(reader)?;
            }
            Err(err) => return Err(CiteError::BibParse(format!("malformed CSL XML: {err}"))),
            _ => {}
        }
    }
    Ok(())
}

fn parse_locale_date(
    reader: &mut Reader<&[u8]>,
    e: &BytesStart<'_>,
    warnings: &mut Vec<String>,
) -> Result<CslLocaleDateDef, CiteError> {
    let mut def = CslLocaleDateDef::default();
    for a in e.attributes().flatten() {
        let k = xml_local_name(a.key.as_ref());
        if let Some(v) = attr_str(&a) {
            match k {
                "form" => def.form = v,
                "delimiter" => def.delimiter = Some(v),
                _ => {}
            }
        }
    }
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::End(ev)) if xml_local_name(ev.name().as_ref()) == "date" => break,
            Ok(Event::Empty(ev)) if xml_local_name(ev.name().as_ref()) == "date-part" => {
                def.parts.push(parse_date_part(&ev, warnings));
            }
            Ok(Event::Start(ev)) if xml_local_name(ev.name().as_ref()) == "date-part" => {
                def.parts.push(parse_date_part(&ev, warnings));
                skip_element(reader)?;
            }
            Ok(Event::Start(_)) => skip_element(reader)?,
            Err(err) => return Err(CiteError::BibParse(format!("malformed CSL XML: {err}"))),
            _ => {}
        }
    }
    Ok(def)
}

fn parse_sort_block(
    reader: &mut Reader<&[u8]>,
    warnings: &mut Vec<String>,
) -> Result<Vec<CslSortKey>, CiteError> {
    let mut keys = Vec::new();
    let parse_key = |ev: &BytesStart<'_>, warnings: &mut Vec<String>| -> CslSortKey {
        let mut sk = CslSortKey::default();
        for a in ev.attributes().flatten() {
            let k = xml_local_name(a.key.as_ref()).to_string();
            let Some(v) = attr_str(&a) else {
                continue;
            };
            match k.as_str() {
                "variable" => sk.variable = Some(v),
                "macro" => sk.macro_name = Some(v),
                "sort" => sk.descending = v.trim().eq_ignore_ascii_case("descending"),
                "names-min" => sk.names_min = v.trim().parse().ok(),
                "names-use-first" => sk.names_use_first = v.trim().parse().ok(),
                "names-use-last" => sk.names_use_last = parse_bool_attr(&v),
                _ => warnings.push(format!("ignored <sort><key> attribute '{k}'")),
            }
        }
        sk
    };
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::End(ev)) if xml_local_name(ev.name().as_ref()) == "sort" => break,
            Ok(Event::Empty(ev)) if xml_local_name(ev.name().as_ref()) == "key" => {
                keys.push(parse_key(&ev, warnings));
            }
            Ok(Event::Start(ev)) if xml_local_name(ev.name().as_ref()) == "key" => {
                keys.push(parse_key(&ev, warnings));
                skip_element(reader)?;
            }
            Ok(Event::Start(_)) => skip_element(reader)?,
            Err(err) => return Err(CiteError::BibParse(format!("malformed CSL XML: {err}"))),
            _ => {}
        }
    }
    Ok(keys)
}

fn parse_text_node(e: &BytesStart<'_>, warnings: &mut Vec<String>) -> Option<CslText> {
    let mut var = None;
    let mut mac = None;
    let mut term = None;
    let mut val_lit = None;
    let mut form = None;
    let mut plural = None;
    let mut strip_periods = false;
    let mut quotes = false;
    let mut text_case = None;
    let mut formatting = CslFormatting::default();

    for a in e.attributes().flatten() {
        let key = xml_local_name(a.key.as_ref()).to_string();
        let Some(v) = attr_str(&a) else {
            continue;
        };
        if try_parse_formatting_attr(&key, v.clone(), &mut formatting) {
            continue;
        }
        match key.as_str() {
            "variable" => var = Some(v),
            "macro" => mac = Some(v),
            "term" => term = Some(v),
            "value" => val_lit = Some(v),
            "form" => form = Some(v),
            "plural" => plural = parse_bool_attr(&v),
            "strip-periods" => strip_periods = parse_bool_attr(&v).unwrap_or(false),
            "quotes" => quotes = parse_bool_attr(&v).unwrap_or(false),
            "text-case" => text_case = parse_text_case(&v),
            _ => warnings.push(format!("ignored <text> attribute '{key}'")),
        }
    }

    let source = if let Some(v) = var {
        CslTextSource::Variable(v)
    } else if let Some(m) = mac {
        CslTextSource::Macro(m)
    } else if let Some(t) = term {
        CslTextSource::Term(t)
    } else if let Some(v) = val_lit {
        CslTextSource::Value(v)
    } else {
        warnings.push("<text> element missing variable/macro/term/value".to_string());
        return None;
    };

    Some(CslText {
        source,
        form,
        plural,
        strip_periods,
        quotes,
        text_case,
        formatting,
    })
}

fn parse_label_node(e: &BytesStart<'_>, warnings: &mut Vec<String>) -> CslLabel {
    let mut lbl = CslLabel::default();
    for a in e.attributes().flatten() {
        let key = xml_local_name(a.key.as_ref()).to_string();
        let Some(v) = attr_str(&a) else {
            continue;
        };
        if try_parse_formatting_attr(&key, v.clone(), &mut lbl.formatting) {
            continue;
        }
        match key.as_str() {
            "variable" => lbl.variable = Some(v),
            "form" => lbl.form = Some(v),
            "plural" => lbl.plural = Some(v),
            "strip-periods" => lbl.strip_periods = parse_bool_attr(&v).unwrap_or(false),
            "text-case" => lbl.text_case = parse_text_case(&v),
            _ => warnings.push(format!("ignored <label> attribute '{key}'")),
        }
    }
    lbl
}

fn parse_number_node(e: &BytesStart<'_>, warnings: &mut Vec<String>) -> CslNumber {
    let mut num = CslNumber {
        form: "numeric".to_string(),
        ..Default::default()
    };
    for a in e.attributes().flatten() {
        let key = xml_local_name(a.key.as_ref()).to_string();
        let Some(v) = attr_str(&a) else {
            continue;
        };
        if try_parse_formatting_attr(&key, v.clone(), &mut num.formatting) {
            continue;
        }
        match key.as_str() {
            "variable" => num.variable = v,
            "form" => num.form = v,
            "text-case" => num.text_case = parse_text_case(&v),
            _ => warnings.push(format!("ignored <number> attribute '{key}'")),
        }
    }
    num
}

fn parse_name_attrs(e: &BytesStart<'_>, warnings: &mut Vec<String>) -> CslName {
    let mut name = CslName::default();
    for a in e.attributes().flatten() {
        let key = xml_local_name(a.key.as_ref()).to_string();
        let Some(v) = attr_str(&a) else {
            continue;
        };
        if try_parse_formatting_attr(&key, v.clone(), &mut name.formatting) {
            continue;
        }
        if key == "form" {
            name.inheritable.name_form = Some(v);
            continue;
        }
        if key == "delimiter" {
            name.inheritable.name_delimiter = Some(v);
            continue;
        }
        if !try_parse_inheritable_attr(&key, v, &mut name.inheritable, warnings) {
            warnings.push(format!("ignored <name> attribute '{key}'"));
        }
    }
    name
}

fn parse_name_element(
    reader: &mut Reader<&[u8]>,
    e: &BytesStart<'_>,
    is_empty: bool,
    warnings: &mut Vec<String>,
) -> Result<CslName, CiteError> {
    let mut name = parse_name_attrs(e, warnings);
    if is_empty {
        return Ok(name);
    }
    let parse_part = |ev: &BytesStart<'_>, warnings: &mut Vec<String>| -> CslNamePart {
        let mut part = CslNamePart {
            name: String::new(),
            text_case: None,
            formatting: CslFormatting::default(),
        };
        for a in ev.attributes().flatten() {
            let k = xml_local_name(a.key.as_ref()).to_string();
            let Some(v) = attr_str(&a) else {
                continue;
            };
            if try_parse_formatting_attr(&k, v.clone(), &mut part.formatting) {
                continue;
            }
            match k.as_str() {
                "name" => part.name = v,
                "text-case" => part.text_case = parse_text_case(&v),
                _ => warnings.push(format!("ignored <name-part> attribute '{k}'")),
            }
        }
        part
    };

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::End(ev)) if xml_local_name(ev.name().as_ref()) == "name" => break,
            Ok(Event::Empty(ev)) if xml_local_name(ev.name().as_ref()) == "name-part" => {
                name.name_parts.push(parse_part(&ev, warnings));
            }
            Ok(Event::Start(ev)) if xml_local_name(ev.name().as_ref()) == "name-part" => {
                name.name_parts.push(parse_part(&ev, warnings));
                skip_element(reader)?;
            }
            Ok(Event::Start(_)) => skip_element(reader)?,
            Err(err) => return Err(CiteError::BibParse(format!("malformed CSL XML: {err}"))),
            _ => {}
        }
    }
    Ok(name)
}

fn parse_et_al(e: &BytesStart<'_>, warnings: &mut Vec<String>) -> CslEtAl {
    let mut ea = CslEtAl::default();
    for a in e.attributes().flatten() {
        let key = xml_local_name(a.key.as_ref()).to_string();
        let Some(v) = attr_str(&a) else {
            continue;
        };
        if try_parse_formatting_attr(&key, v.clone(), &mut ea.formatting) {
            continue;
        }
        if key == "term" {
            ea.term = Some(v);
        } else {
            warnings.push(format!("ignored <et-al> attribute '{key}'"));
        }
    }
    ea
}

fn parse_names_element(
    reader: &mut Reader<&[u8]>,
    e: &BytesStart<'_>,
    is_empty: bool,
    warnings: &mut Vec<String>,
) -> Result<CslNames, CiteError> {
    let mut names = CslNames::default();
    for a in e.attributes().flatten() {
        let key = xml_local_name(a.key.as_ref()).to_string();
        let Some(v) = attr_str(&a) else {
            continue;
        };
        if try_parse_formatting_attr(&key, v.clone(), &mut names.formatting) {
            continue;
        }
        if key == "variable" {
            names.variables = v.split_whitespace().map(|s| s.to_string()).collect();
        } else {
            warnings.push(format!("ignored <names> attribute '{key}'"));
        }
    }
    if is_empty {
        return Ok(names);
    }

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::End(ev)) if xml_local_name(ev.name().as_ref()) == "names" => break,
            Ok(Event::Empty(ev)) => {
                let tag = xml_local_name(ev.name().as_ref()).to_string();
                match tag.as_str() {
                    "name" => {
                        names
                            .children
                            .push(CslNamesChild::Name(Box::new(parse_name_element(
                                reader, &ev, true, warnings,
                            )?)))
                    }
                    "et-al" => names
                        .children
                        .push(CslNamesChild::EtAl(parse_et_al(&ev, warnings))),
                    "label" => names
                        .children
                        .push(CslNamesChild::Label(parse_label_node(&ev, warnings))),
                    "substitute" => {}
                    _ => warnings.push(format!("ignored empty <names> child <{tag}>")),
                }
            }
            Ok(Event::Start(ev)) => {
                let tag = xml_local_name(ev.name().as_ref()).to_string();
                match tag.as_str() {
                    "name" => {
                        names
                            .children
                            .push(CslNamesChild::Name(Box::new(parse_name_element(
                                reader, &ev, false, warnings,
                            )?)))
                    }
                    "et-al" => {
                        names
                            .children
                            .push(CslNamesChild::EtAl(parse_et_al(&ev, warnings)));
                        skip_element(reader)?;
                    }
                    "label" => {
                        names
                            .children
                            .push(CslNamesChild::Label(parse_label_node(&ev, warnings)));
                        skip_element(reader)?;
                    }
                    "substitute" => {
                        names.substitute = parse_nodes(reader, "substitute", warnings)?;
                    }
                    _ => {
                        warnings.push(format!("ignored <names> child <{tag}>"));
                        skip_element(reader)?;
                    }
                }
            }
            Err(err) => return Err(CiteError::BibParse(format!("malformed CSL XML: {err}"))),
            _ => {}
        }
    }
    Ok(names)
}

fn parse_date_element(
    reader: &mut Reader<&[u8]>,
    e: &BytesStart<'_>,
    is_empty: bool,
    warnings: &mut Vec<String>,
) -> Result<CslDate, CiteError> {
    let mut date = CslDate::default();
    for a in e.attributes().flatten() {
        let key = xml_local_name(a.key.as_ref()).to_string();
        let Some(v) = attr_str(&a) else {
            continue;
        };
        if try_parse_formatting_attr(&key, v.clone(), &mut date.formatting) {
            continue;
        }
        match key.as_str() {
            "variable" => date.variable = v,
            "form" => date.form = Some(v),
            "date-parts" => date.date_parts = Some(v),
            "text-case" => date.text_case = parse_text_case(&v),
            _ => warnings.push(format!("ignored <date> attribute '{key}'")),
        }
    }
    if is_empty {
        return Ok(date);
    }
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::End(ev)) if xml_local_name(ev.name().as_ref()) == "date" => break,
            Ok(Event::Empty(ev)) if xml_local_name(ev.name().as_ref()) == "date-part" => {
                date.parts.push(parse_date_part(&ev, warnings));
            }
            Ok(Event::Start(ev)) if xml_local_name(ev.name().as_ref()) == "date-part" => {
                date.parts.push(parse_date_part(&ev, warnings));
                skip_element(reader)?;
            }
            Ok(Event::Start(_)) => skip_element(reader)?,
            Err(err) => return Err(CiteError::BibParse(format!("malformed CSL XML: {err}"))),
            _ => {}
        }
    }
    Ok(date)
}

fn parse_condition(e: &BytesStart<'_>, warnings: &mut Vec<String>) -> CslCondition {
    let mut cond = CslCondition::default();
    let split_ws = |v: &str| -> Vec<String> {
        v.split_whitespace()
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
            .collect()
    };
    for a in e.attributes().flatten() {
        let key = xml_local_name(a.key.as_ref()).to_string();
        let Some(v) = attr_str(&a) else {
            continue;
        };
        match key.as_str() {
            "match" => {
                cond.match_mode = match v.trim().to_ascii_lowercase().as_str() {
                    "any" => MatchMode::Any,
                    "none" => MatchMode::None,
                    _ => MatchMode::All,
                };
            }
            "type" => cond.types = split_ws(&v),
            "variable" => cond.variables = split_ws(&v),
            "is-numeric" => cond.is_numeric = split_ws(&v),
            "is-uncertain-date" => cond.is_uncertain_date = split_ws(&v),
            "position" => cond.positions = split_ws(&v),
            "locator" => cond.locators = split_ws(&v),
            "disambiguate" => cond.disambiguate = parse_bool_attr(&v),
            _ => warnings.push(format!("ignored <if>/<else-if> attribute '{key}'")),
        }
    }
    cond
}

fn parse_choose_element(
    reader: &mut Reader<&[u8]>,
    warnings: &mut Vec<String>,
) -> Result<Vec<CslChooseBranch>, CiteError> {
    let mut branches = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::End(ev)) if xml_local_name(ev.name().as_ref()) == "choose" => break,
            Ok(Event::Empty(ev)) => {
                let tag = xml_local_name(ev.name().as_ref()).to_string();
                match tag.as_str() {
                    "if" | "else-if" => branches.push(CslChooseBranch {
                        condition: Some(parse_condition(&ev, warnings)),
                        children: Vec::new(),
                    }),
                    "else" => branches.push(CslChooseBranch {
                        condition: None,
                        children: Vec::new(),
                    }),
                    _ => {}
                }
            }
            Ok(Event::Start(ev)) => {
                let tag = xml_local_name(ev.name().as_ref()).to_string();
                match tag.as_str() {
                    "if" | "else-if" => {
                        let cond = parse_condition(&ev, warnings);
                        let children = parse_nodes(reader, &tag, warnings)?;
                        branches.push(CslChooseBranch {
                            condition: Some(cond),
                            children,
                        });
                    }
                    "else" => {
                        let children = parse_nodes(reader, "else", warnings)?;
                        branches.push(CslChooseBranch {
                            condition: None,
                            children,
                        });
                    }
                    _ => {
                        warnings.push(format!("ignored <choose> child <{tag}>"));
                        skip_element(reader)?;
                    }
                }
            }
            Err(err) => return Err(CiteError::BibParse(format!("malformed CSL XML: {err}"))),
            _ => {}
        }
    }
    Ok(branches)
}

fn parse_nodes(
    reader: &mut Reader<&[u8]>,
    end_tag: &str,
    warnings: &mut Vec<String>,
) -> Result<Vec<CslNode>, CiteError> {
    let mut nodes = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::End(ev)) if xml_local_name(ev.name().as_ref()) == end_tag => break,
            Ok(Event::Empty(ev)) => {
                let tag = xml_local_name(ev.name().as_ref()).to_string();
                match tag.as_str() {
                    "text" => {
                        if let Some(t) = parse_text_node(&ev, warnings) {
                            nodes.push(CslNode::Text(t));
                        }
                    }
                    "label" => nodes.push(CslNode::Label(parse_label_node(&ev, warnings))),
                    "number" => nodes.push(CslNode::Number(parse_number_node(&ev, warnings))),
                    "names" => nodes.push(CslNode::Names(parse_names_element(
                        reader, &ev, true, warnings,
                    )?)),
                    "date" => nodes.push(CslNode::Date(parse_date_element(
                        reader, &ev, true, warnings,
                    )?)),
                    "group" | "choose" => {}
                    _ => warnings.push(format!("ignored empty CSL node <{tag}>")),
                }
            }
            Ok(Event::Start(ev)) => {
                let tag = xml_local_name(ev.name().as_ref()).to_string();
                match tag.as_str() {
                    "text" => {
                        if let Some(t) = parse_text_node(&ev, warnings) {
                            nodes.push(CslNode::Text(t));
                        }
                        skip_element(reader)?;
                    }
                    "label" => {
                        nodes.push(CslNode::Label(parse_label_node(&ev, warnings)));
                        skip_element(reader)?;
                    }
                    "number" => {
                        nodes.push(CslNode::Number(parse_number_node(&ev, warnings)));
                        skip_element(reader)?;
                    }
                    "group" => {
                        let mut fmt = CslFormatting::default();
                        for a in ev.attributes().flatten() {
                            let k = xml_local_name(a.key.as_ref()).to_string();
                            if let Some(v) = attr_str(&a)
                                && !try_parse_formatting_attr(&k, v, &mut fmt)
                            {
                                warnings.push(format!("ignored <group> attribute '{k}'"));
                            }
                        }
                        let children = parse_nodes(reader, "group", warnings)?;
                        nodes.push(CslNode::Group(CslGroup {
                            formatting: fmt,
                            children,
                        }));
                    }
                    "names" => nodes.push(CslNode::Names(parse_names_element(
                        reader, &ev, false, warnings,
                    )?)),
                    "date" => nodes.push(CslNode::Date(parse_date_element(
                        reader, &ev, false, warnings,
                    )?)),
                    "choose" => {
                        let branches = parse_choose_element(reader, warnings)?;
                        nodes.push(CslNode::Choose(branches));
                    }
                    _ => {
                        warnings.push(format!("ignored CSL node <{tag}>"));
                        skip_element(reader)?;
                    }
                }
            }
            Err(err) => return Err(CiteError::BibParse(format!("malformed CSL XML: {err}"))),
            _ => {}
        }
    }
    Ok(nodes)
}

fn parse_layout_element(
    reader: &mut Reader<&[u8]>,
    e: &BytesStart<'_>,
    is_empty: bool,
    warnings: &mut Vec<String>,
) -> Result<CslLayout, CiteError> {
    let mut layout = CslLayout::default();
    for a in e.attributes().flatten() {
        let key = xml_local_name(a.key.as_ref()).to_string();
        let Some(v) = attr_str(&a) else {
            continue;
        };
        if try_parse_formatting_attr(&key, v.clone(), &mut layout.formatting) {
            continue;
        }
        if key == "locale" {
            layout.locale = Some(v);
        } else {
            warnings.push(format!("ignored <layout> attribute '{key}'"));
        }
    }
    if !is_empty {
        layout.nodes = parse_nodes(reader, "layout", warnings)?;
    }
    Ok(layout)
}

fn parse_citation_section(
    reader: &mut Reader<&[u8]>,
    e: &BytesStart<'_>,
    is_empty: bool,
    warnings: &mut Vec<String>,
) -> Result<CslCitationSection, CiteError> {
    let mut sec = CslCitationSection {
        near_note_distance: 5,
        ..Default::default()
    };
    for a in e.attributes().flatten() {
        let key = xml_local_name(a.key.as_ref()).to_string();
        let Some(v) = attr_str(&a) else {
            continue;
        };
        if try_parse_inheritable_attr(&key, v.clone(), &mut sec.inheritable, warnings) {
            continue;
        }
        match key.as_str() {
            "collapse" => sec.collapse = parse_collapse_mode(&v),
            "cite-group-delimiter" => sec.cite_group_delimiter = Some(v),
            "after-collapse-delimiter" => sec.after_collapse_delimiter = Some(v),
            "year-suffix-delimiter" => sec.year_suffix_delimiter = Some(v),
            "disambiguate-add-year-suffix" => {
                sec.disambiguate_add_year_suffix = parse_bool_attr(&v).unwrap_or(false)
            }
            "disambiguate-add-names" => {
                sec.disambiguate_add_names = parse_bool_attr(&v).unwrap_or(false)
            }
            "disambiguate-add-givenname" => {
                sec.disambiguate_add_givenname = parse_bool_attr(&v).unwrap_or(false)
            }
            "givenname-disambiguation-rule" => {}
            "near-note-distance" => {
                sec.near_note_distance = v.trim().parse().unwrap_or(5);
            }
            _ => warnings.push(format!("ignored <citation> attribute '{key}'")),
        }
    }
    if is_empty {
        return Ok(sec);
    }

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::End(ev)) if xml_local_name(ev.name().as_ref()) == "citation" => break,
            Ok(Event::Empty(ev)) => {
                let tag = xml_local_name(ev.name().as_ref()).to_string();
                match tag.as_str() {
                    "layout" => sec
                        .layouts
                        .push(parse_layout_element(reader, &ev, true, warnings)?),
                    "sort" => {}
                    _ => warnings.push(format!("ignored empty <citation> child <{tag}>")),
                }
            }
            Ok(Event::Start(ev)) => {
                let tag = xml_local_name(ev.name().as_ref()).to_string();
                match tag.as_str() {
                    "sort" => sec.sort_keys = parse_sort_block(reader, warnings)?,
                    "layout" => sec
                        .layouts
                        .push(parse_layout_element(reader, &ev, false, warnings)?),
                    _ => {
                        warnings.push(format!("ignored <citation> child <{tag}>"));
                        skip_element(reader)?;
                    }
                }
            }
            Err(err) => return Err(CiteError::BibParse(format!("malformed CSL XML: {err}"))),
            _ => {}
        }
    }
    Ok(sec)
}

fn parse_bibliography_section(
    reader: &mut Reader<&[u8]>,
    e: &BytesStart<'_>,
    is_empty: bool,
    warnings: &mut Vec<String>,
) -> Result<CslBibliographySection, CiteError> {
    let mut sec = CslBibliographySection {
        subsequent_author_substitute_rule: "complete-all".to_string(),
        ..Default::default()
    };
    for a in e.attributes().flatten() {
        let key = xml_local_name(a.key.as_ref()).to_string();
        let Some(v) = attr_str(&a) else {
            continue;
        };
        if try_parse_inheritable_attr(&key, v.clone(), &mut sec.inheritable, warnings) {
            continue;
        }
        match key.as_str() {
            "hanging-indent" => sec.hanging_indent = parse_bool_attr(&v).unwrap_or(false),
            "second-field-align" => sec.second_field_align = Some(v),
            "subsequent-author-substitute" => sec.subsequent_author_substitute = Some(v),
            "subsequent-author-substitute-rule" => sec.subsequent_author_substitute_rule = v,
            "entry-spacing" | "line-spacing" => {}
            _ => warnings.push(format!("ignored <bibliography> attribute '{key}'")),
        }
    }
    if is_empty {
        return Ok(sec);
    }

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::End(ev)) if xml_local_name(ev.name().as_ref()) == "bibliography" => break,
            Ok(Event::Empty(ev)) => {
                let tag = xml_local_name(ev.name().as_ref()).to_string();
                match tag.as_str() {
                    "layout" => sec
                        .layouts
                        .push(parse_layout_element(reader, &ev, true, warnings)?),
                    "sort" => {}
                    _ => warnings.push(format!("ignored empty <bibliography> child <{tag}>")),
                }
            }
            Ok(Event::Start(ev)) => {
                let tag = xml_local_name(ev.name().as_ref()).to_string();
                match tag.as_str() {
                    "sort" => sec.sort_keys = parse_sort_block(reader, warnings)?,
                    "layout" => sec
                        .layouts
                        .push(parse_layout_element(reader, &ev, false, warnings)?),
                    _ => {
                        warnings.push(format!("ignored <bibliography> child <{tag}>"));
                        skip_element(reader)?;
                    }
                }
            }
            Err(err) => return Err(CiteError::BibParse(format!("malformed CSL XML: {err}"))),
            _ => {}
        }
    }
    Ok(sec)
}

fn find_parent_csl_file_with_ambient(
    parent_href: &str,
    styles_dir: Option<&Path>,
    child_dir: Option<&Path>,
    allow_ambient_fallback: bool,
    ambient_dir_override: Option<&Path>,
) -> Result<Option<PathBuf>, CiteError> {
    let trimmed_href = parent_href.trim();
    let href_no_frag = trimmed_href.split('#').next().unwrap_or(trimmed_href);
    let href_no_query = href_no_frag.split('?').next().unwrap_or(href_no_frag);
    if trimmed_href.is_empty()
        || trimmed_href.bytes().any(|b| b <= 0x1f || b == 0x7f)
        || href_no_query.contains('\\')
        || href_no_query.split(['/', '\\']).any(|seg| seg == "..")
    {
        return Err(CiteError::BibParse(format!(
            "unsafe independent-parent CSL reference '{parent_href}'"
        )));
    }

    let parent_slug = slug_from_uri_or_path(trimmed_href, None);
    let safe_slug = crate::csl_styles::validate_safe_csl_slug(&parent_slug)?;
    let target_name = format!("{safe_slug}.csl");

    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = styles_dir {
        search_dirs.push(d.to_path_buf());
    }
    if let Some(d) = child_dir
        && !search_dirs.iter().any(|existing| existing == d)
    {
        search_dirs.push(d.to_path_buf());
    }
    if allow_ambient_fallback {
        let ambient = ambient_dir_override
            .map(Path::to_path_buf)
            .or_else(|| discover_zotero_styles_dir(None, None));
        if let Some(d) = ambient
            && !search_dirs.iter().any(|existing| existing == &d)
        {
            search_dirs.push(d);
        }
    }

    for dir in &search_dirs {
        let candidate = dir.join(&target_name);
        if fs::symlink_metadata(&candidate).is_err() {
            continue;
        }
        let canon_dir = fs::canonicalize(dir)?;
        let canon_cand = fs::canonicalize(&candidate).map_err(|err| {
            CiteError::BibParse(format!(
                "unsafe independent-parent CSL target '{safe_slug}': {err}"
            ))
        })?;
        if !canon_cand.starts_with(&canon_dir)
            || canon_cand.parent() != Some(canon_dir.as_path())
            || !canon_cand.is_file()
        {
            return Err(CiteError::BibParse(format!(
                "unsafe independent-parent CSL target '{safe_slug}' resolves outside styles directory"
            )));
        }
        return Ok(Some(canon_cand));
    }
    Ok(None)
}

fn find_parent_csl_file(
    parent_href: &str,
    styles_dir: Option<&Path>,
    child_dir: Option<&Path>,
    allow_ambient_fallback: bool,
) -> Result<Option<PathBuf>, CiteError> {
    find_parent_csl_file_with_ambient(
        parent_href,
        styles_dir,
        child_dir,
        allow_ambient_fallback,
        None,
    )
}

impl CompiledCslStyle {
    /// Compiles a CSL 1.0.2 stylesheet from a file path, resolving `<link rel="independent-parent"/>`
    /// from `styles_dir`, the file's parent directory, or (when `styles_dir` is `None`) the
    /// discovered Zotero styles directory.
    pub fn from_file(path: &Path, styles_dir: Option<&Path>) -> Result<Self, CiteError> {
        Self::from_file_depth(path, styles_dir, 0, styles_dir.is_none())
    }

    /// Compiles a CSL 1.0.2 stylesheet from a file path inside a sandbox, disabling ambient
    /// host `discover_zotero_styles_dir` fallback even when `styles_dir` is `None`.
    pub fn from_file_sandboxed(path: &Path, styles_dir: Option<&Path>) -> Result<Self, CiteError> {
        Self::from_file_depth(path, styles_dir, 0, false)
    }

    fn resolve_dependent_parent(
        mut parsed: Self,
        styles_dir: Option<&Path>,
        child_dir: Option<&Path>,
        depth: usize,
        allow_ambient_fallback: bool,
    ) -> Result<Self, CiteError> {
        if let Some(ref parent_href) = parsed.independent_parent {
            if depth >= MAX_PARENT_DEPTH {
                return Err(CiteError::BibParse(format!(
                    "dependent CSL parent chain exceeded max depth {MAX_PARENT_DEPTH} at '{parent_href}'"
                )));
            }
            let has_own_body = parsed.citation.layouts.iter().any(|l| !l.nodes.is_empty())
                || parsed
                    .bibliography
                    .as_ref()
                    .is_some_and(|b| b.layouts.iter().any(|l| !l.nodes.is_empty()));
            if !has_own_body {
                let parent_path = find_parent_csl_file(
                    parent_href,
                    styles_dir,
                    child_dir,
                    allow_ambient_fallback,
                )?
                .ok_or_else(|| {
                    CiteError::BibParse(format!(
                        "dependent CSL style '{}' requires independent-parent '{}' which was not found in styles_dir",
                        parsed.slug, parent_href
                    ))
                })?;
                let mut parent = Self::from_file_depth(
                    &parent_path,
                    styles_dir,
                    depth + 1,
                    allow_ambient_fallback,
                )?;
                parent.id = parsed.id;
                parent.title = parsed.title;
                parent.slug = parsed.slug;
                if parsed.citation_format_hint.is_some() {
                    parent.citation_format_hint = parsed.citation_format_hint;
                }
                if parsed.default_locale.is_some() {
                    parent.default_locale = parsed.default_locale;
                }
                if !parsed.locales.is_empty() {
                    parent.locales.extend(parsed.locales);
                }
                parent.independent_parent = Some(parent_href.clone());
                parent.parse_warnings.append(&mut parsed.parse_warnings);
                return Ok(parent);
            }
        }
        Ok(parsed)
    }

    fn from_file_depth(
        path: &Path,
        styles_dir: Option<&Path>,
        depth: usize,
        allow_ambient_fallback: bool,
    ) -> Result<Self, CiteError> {
        let xml = fs::read_to_string(path)?;
        let parsed = Self::parse_xml_with_path(&xml, Some(path))?;
        Self::resolve_dependent_parent(
            parsed,
            styles_dir,
            path.parent(),
            depth,
            allow_ambient_fallback,
        )
    }

    pub(crate) fn parse_xml_with_path(
        xml: &str,
        file_path: Option<&Path>,
    ) -> Result<Self, CiteError> {
        let mut reader = Reader::from_str(xml);
        reader.config_mut().trim_text(false);

        let mut warnings = Vec::new();
        let mut seen_style = false;
        let mut id = String::new();
        let mut title = String::new();
        let mut citation_format_hint = None;
        let mut independent_parent = None;
        let mut style_class = CslStyleClass::InText;
        let mut default_locale = None;
        let mut demote_non_dropping_particle = DemoteNonDroppingParticle::DisplayAndSort;
        let mut page_range_format = None;
        let mut initialize_with_hyphen = true;
        let mut inheritable = CslInheritableOptions::default();
        let mut locales = Vec::new();
        let mut macros = HashMap::new();
        let mut citation = CslCitationSection::default();
        let mut bibliography = None;

        loop {
            match reader.read_event() {
                Ok(Event::Eof) => break,
                Ok(Event::Start(ev)) => {
                    let tag = xml_local_name(ev.name().as_ref()).to_string();
                    if !seen_style {
                        if tag != "style" {
                            return Err(CiteError::BibParse(format!(
                                "invalid CSL file: expected <style> root, got <{tag}>"
                            )));
                        }
                        seen_style = true;
                        for a in ev.attributes().flatten() {
                            let key = xml_local_name(a.key.as_ref()).to_string();
                            let Some(v) = attr_str(&a) else {
                                continue;
                            };
                            if try_parse_inheritable_attr(
                                &key,
                                v.clone(),
                                &mut inheritable,
                                &mut warnings,
                            ) {
                                continue;
                            }
                            match key.as_str() {
                                "xmlns" | "version" | "lang" => {}
                                "class" => {
                                    style_class = if v.trim().eq_ignore_ascii_case("note") {
                                        CslStyleClass::Note
                                    } else {
                                        CslStyleClass::InText
                                    };
                                }
                                "default-locale" => {
                                    let t = v.trim();
                                    if !t.is_empty() {
                                        default_locale = Some(t.to_string());
                                    }
                                }
                                "demote-non-dropping-particle" => {
                                    demote_non_dropping_particle =
                                        match v.trim().to_ascii_lowercase().as_str() {
                                            "never" => DemoteNonDroppingParticle::Never,
                                            "sort-only" => DemoteNonDroppingParticle::SortOnly,
                                            _ => DemoteNonDroppingParticle::DisplayAndSort,
                                        };
                                }
                                "page-range-format" => {
                                    page_range_format = parse_page_range_format(&v);
                                    if page_range_format.is_none() {
                                        warnings
                                            .push(format!("unsupported page-range-format='{v}'"));
                                    }
                                }
                                "initialize-with-hyphen" => {
                                    initialize_with_hyphen = parse_bool_attr(&v).unwrap_or(true);
                                }
                                _ => warnings.push(format!("ignored <style> attribute '{key}'")),
                            }
                        }
                        continue;
                    }

                    match tag.as_str() {
                        "info" => {
                            parse_info_section(
                                &mut reader,
                                &mut id,
                                &mut title,
                                &mut citation_format_hint,
                                &mut independent_parent,
                            )?;
                        }
                        "locale" => {
                            locales.push(parse_locale_section(&mut reader, &ev, &mut warnings)?);
                        }
                        "macro" => {
                            let mut name = String::new();
                            for a in ev.attributes().flatten() {
                                if xml_local_name(a.key.as_ref()) == "name"
                                    && let Some(v) = attr_str(&a)
                                {
                                    name = v;
                                }
                            }
                            let body = parse_nodes(&mut reader, "macro", &mut warnings)?;
                            if !name.is_empty() {
                                macros.insert(name, body);
                            }
                        }
                        "citation" => {
                            citation =
                                parse_citation_section(&mut reader, &ev, false, &mut warnings)?;
                        }
                        "bibliography" => {
                            bibliography = Some(parse_bibliography_section(
                                &mut reader,
                                &ev,
                                false,
                                &mut warnings,
                            )?);
                        }
                        _ => {
                            warnings.push(format!("ignored <style> child <{tag}>"));
                            skip_element(&mut reader)?;
                        }
                    }
                }
                Ok(Event::Empty(ev)) if seen_style => {
                    let tag = xml_local_name(ev.name().as_ref()).to_string();
                    match tag.as_str() {
                        "citation" => {
                            citation =
                                parse_citation_section(&mut reader, &ev, true, &mut warnings)?;
                        }
                        "bibliography" => {
                            bibliography = Some(parse_bibliography_section(
                                &mut reader,
                                &ev,
                                true,
                                &mut warnings,
                            )?);
                        }
                        "locale" | "macro" | "info" => {}
                        _ => warnings.push(format!("ignored empty <style> child <{tag}>")),
                    }
                }
                Ok(Event::End(ev)) if xml_local_name(ev.name().as_ref()) == "style" => break,
                Err(err) => {
                    return Err(CiteError::BibParse(format!("malformed CSL XML: {err}")));
                }
                _ => {}
            }
        }

        if !seen_style {
            return Err(CiteError::BibParse(
                "invalid CSL file: missing <style> root".to_string(),
            ));
        }

        let slug = slug_from_uri_or_path(&id, file_path);
        Ok(Self {
            id,
            title,
            slug,
            citation_format_hint,
            style_class,
            default_locale,
            demote_non_dropping_particle,
            page_range_format,
            initialize_with_hyphen,
            inheritable,
            locales,
            macros,
            citation,
            bibliography,
            independent_parent,
            parse_warnings: warnings,
        })
    }

    /// Returns `true` when the stylesheet has no rendering nodes (e.g. a minimal test stub
    /// `<citation><layout/></citation>` with no `<bibliography>`).
    pub fn is_stub(&self) -> bool {
        let cit_empty = self.citation.layouts.iter().all(|l| l.nodes.is_empty());
        let bib_empty = self
            .bibliography
            .as_ref()
            .is_none_or(|b| b.layouts.iter().all(|l| l.nodes.is_empty()));
        cit_empty && bib_empty
    }

    /// Returns the effective BCP-47 locale tag (`"en-US"` by default).
    pub fn effective_locale(&self, override_locale: Option<&str>) -> String {
        override_locale
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| self.default_locale.as_deref())
            .unwrap_or("en-US")
            .to_string()
    }

    /// Overrides the style's `default-locale` (for example when `switch-style --locale` is passed).
    pub fn set_locale_override(&mut self, locale: &str) {
        let trimmed = locale.trim();
        if !trimmed.is_empty() {
            self.default_locale = Some(trimmed.to_string());
        }
    }

    /// Returns the best matching built-in `PreviewCiteStyle` classification for reporting.
    pub fn inferred_preview_style(&self) -> PreviewCiteStyle {
        infer_preview_style(
            &self.slug,
            self.citation_format_hint.as_deref(),
            self.default_locale.as_deref(),
        )
    }
}

fn parse_info_section(
    reader: &mut Reader<&[u8]>,
    id: &mut String,
    title: &mut String,
    citation_format_hint: &mut Option<String>,
    independent_parent: &mut Option<String>,
) -> Result<(), CiteError> {
    let mut depth = 1usize;
    let mut active_tag: Option<String> = None;
    let mut buf = String::new();
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ev)) => {
                depth += 1;
                let tag = xml_local_name(ev.name().as_ref()).to_string();
                if depth == 2 {
                    match tag.as_str() {
                        "id" | "title" => {
                            buf.clear();
                            active_tag = Some(tag);
                        }
                        "category" => {
                            for a in ev.attributes().flatten() {
                                if xml_local_name(a.key.as_ref()) == "citation-format"
                                    && let Some(v) = attr_str(&a)
                                    && !v.trim().is_empty()
                                {
                                    *citation_format_hint = Some(v.trim().to_string());
                                }
                            }
                        }
                        "link" => extract_parent_link(&ev, independent_parent),
                        _ => {}
                    }
                }
            }
            Ok(Event::Empty(ev)) if depth == 1 => {
                let ev_name = ev.name();
                let tag = xml_local_name(ev_name.as_ref());
                if tag == "category" {
                    for a in ev.attributes().flatten() {
                        if xml_local_name(a.key.as_ref()) == "citation-format"
                            && let Some(v) = attr_str(&a)
                            && !v.trim().is_empty()
                        {
                            *citation_format_hint = Some(v.trim().to_string());
                        }
                    }
                } else if tag == "link" {
                    extract_parent_link(&ev, independent_parent);
                }
            }
            Ok(Event::Text(t)) if active_tag.is_some() => buf.push_str(&t.xml10_content()),
            Ok(Event::GeneralRef(g)) if active_tag.is_some() => {
                if let Ok(decoded) = wordx_span::decode_general_ref(&g) {
                    buf.push_str(&decoded);
                }
            }
            Ok(Event::End(ev)) => {
                let ev_name = ev.name();
                let tag = xml_local_name(ev_name.as_ref());
                if depth == 2
                    && let Some(ref active) = active_tag
                    && active == tag
                {
                    let trimmed = buf.trim();
                    if tag == "id" && id.is_empty() {
                        *id = trimmed.to_string();
                    } else if tag == "title" && title.is_empty() {
                        *title = trimmed.to_string();
                    }
                    active_tag = None;
                    buf.clear();
                }
                depth = depth.saturating_sub(1);
                if depth == 0 && tag == "info" {
                    break;
                }
            }
            Err(err) => return Err(CiteError::BibParse(format!("malformed CSL XML: {err}"))),
            _ => {}
        }
    }
    Ok(())
}

fn extract_parent_link(ev: &BytesStart<'_>, independent_parent: &mut Option<String>) {
    let mut is_parent = false;
    let mut href = None;
    for a in ev.attributes().flatten() {
        let k = xml_local_name(a.key.as_ref());
        if let Some(v) = attr_str(&a) {
            if k == "rel" && v.trim().eq_ignore_ascii_case("independent-parent") {
                is_parent = true;
            } else if k == "href" && !v.trim().is_empty() {
                href = Some(v.trim().to_string());
            }
        }
    }
    if is_parent && independent_parent.is_none() {
        *independent_parent = href;
    }
}

// ---------------------------------------------------------------------------
// Built-in Locale Tables (en-US & zh-CN)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ResolvedLocale {
    punctuation_in_quote: bool,
    limit_day_ordinals_to_day_1: bool,
    terms: HashMap<(String, String), CslTermEntry>,
    dates: HashMap<String, CslLocaleDateDef>,
}

fn builtin_en_us_locale() -> ResolvedLocale {
    let mut terms = HashMap::new();
    let mut ins = |name: &str, form: &str, single: &str, plural: &str| {
        terms.insert(
            (name.to_string(), form.to_string()),
            CslTermEntry::new(single, plural),
        );
    };
    ins("and", "long", "and", "and");
    ins("and", "symbol", "&", "&");
    ins("and others", "long", "and others", "and others");
    ins("et-al", "long", "et al.", "et al.");
    ins("anonymous", "long", "anonymous", "anonymous");
    ins("anonymous", "short", "anon.", "anon.");
    ins("no date", "long", "no date", "no date");
    ins("no date", "short", "n.d.", "n.d.");
    ins("in", "long", "in", "in");
    ins("retrieved", "long", "retrieved", "retrieved");
    ins("from", "long", "from", "from");
    ins("accessed", "long", "accessed", "accessed");
    ins("available at", "long", "available at", "available at");
    ins("online", "long", "online", "online");
    ins(
        "presented at",
        "long",
        "presented at the",
        "presented at the",
    );
    ins("circa", "long", "circa", "circa");
    ins("circa", "short", "c.", "c.");
    ins("ibid", "long", "ibid.", "ibid.");
    ins("open-quote", "long", "\u{201C}", "\u{201C}");
    ins("close-quote", "long", "\u{201D}", "\u{201D}");
    ins("open-inner-quote", "long", "\u{2018}", "\u{2018}");
    ins("close-inner-quote", "long", "\u{2019}", "\u{2019}");
    ins("page-range-delimiter", "long", "\u{2013}", "\u{2013}");

    ins("page", "long", "page", "pages");
    ins("page", "short", "p.", "pp.");
    ins("book", "long", "book", "books");
    ins("book", "short", "bk.", "bks.");
    ins("chapter", "long", "chapter", "chapters");
    ins("chapter", "short", "chap.", "chaps.");
    ins("column", "long", "column", "columns");
    ins("column", "short", "col.", "cols.");
    ins("edition", "long", "edition", "editions");
    ins("edition", "short", "ed.", "eds.");
    ins("figure", "long", "figure", "figures");
    ins("figure", "short", "fig.", "figs.");
    ins("folio", "long", "folio", "folios");
    ins("folio", "short", "fol.", "fols.");
    ins("issue", "long", "number", "numbers");
    ins("issue", "short", "no.", "nos.");
    ins("line", "long", "line", "lines");
    ins("line", "short", "l.", "ll.");
    ins("note", "long", "note", "notes");
    ins("note", "short", "n.", "nn.");
    ins("number", "long", "number", "numbers");
    ins("number", "short", "no.", "nos.");
    ins("opus", "long", "opus", "opera");
    ins("opus", "short", "op.", "opp.");
    ins("paragraph", "long", "paragraph", "paragraphs");
    ins("paragraph", "short", "para.", "paras.");
    ins("paragraph", "symbol", "\u{00B6}", "\u{00B6}\u{00B6}");
    ins("part", "long", "part", "parts");
    ins("part", "short", "pt.", "pts.");
    ins("section", "long", "section", "sections");
    ins("section", "short", "sec.", "secs.");
    ins("section", "symbol", "\u{00A7}", "\u{00A7}\u{00A7}");
    ins("sub-verbo", "long", "sub verbo", "sub verbis");
    ins("sub-verbo", "short", "s.v.", "s.vv.");
    ins("verse", "long", "verse", "verses");
    ins("verse", "short", "v.", "vv.");
    ins("volume", "long", "volume", "volumes");
    ins("volume", "short", "vol.", "vols.");
    ins("appendix", "long", "appendix", "appendices");
    ins("appendix", "short", "app.", "apps.");
    ins("equation", "long", "equation", "equations");
    ins("equation", "short", "eq.", "eqs.");
    ins("table", "long", "table", "tables");
    ins("table", "short", "tbl.", "tbls.");

    ins("editor", "long", "editor", "editors");
    ins("editor", "short", "ed.", "eds.");
    ins("editor", "verb", "edited by", "edited by");
    ins("editor", "verb-short", "ed.", "ed.");
    ins("translator", "long", "translator", "translators");
    ins("translator", "short", "trans.", "trans.");
    ins("translator", "verb", "translated by", "translated by");
    ins("translator", "verb-short", "trans.", "trans.");
    ins("collection-editor", "long", "editor", "editors");
    ins("collection-editor", "short", "ed.", "eds.");
    ins("editorial-director", "long", "editor", "editors");
    ins("editorial-director", "short", "ed.", "eds.");
    ins("container-author", "long", "author", "authors");

    let months_long = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let months_short = [
        "Jan.", "Feb.", "Mar.", "Apr.", "May", "June", "July", "Aug.", "Sept.", "Oct.", "Nov.",
        "Dec.",
    ];
    for (idx, (ml, ms)) in months_long.iter().zip(months_short.iter()).enumerate() {
        let key = format!("month-{:02}", idx + 1);
        ins(&key, "long", ml, ml);
        ins(&key, "short", ms, ms);
    }
    for (idx, s) in ["Spring", "Summer", "Autumn", "Winter"].iter().enumerate() {
        let key = format!("season-{:02}", idx + 1);
        ins(&key, "long", s, s);
    }
    ins("ordinal", "long", "th", "th");
    ins("ordinal-01", "long", "st", "st");
    ins("ordinal-02", "long", "nd", "nd");
    ins("ordinal-03", "long", "rd", "rd");
    ins("ordinal-11", "long", "th", "th");
    ins("ordinal-12", "long", "th", "th");
    ins("ordinal-13", "long", "th", "th");
    let long_ords = [
        "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth",
        "tenth",
    ];
    for (idx, lo) in long_ords.iter().enumerate() {
        let key = format!("long-ordinal-{:02}", idx + 1);
        ins(&key, "long", lo, lo);
    }

    let mut dates = HashMap::new();
    dates.insert(
        "text".to_string(),
        CslLocaleDateDef {
            form: "text".to_string(),
            delimiter: None,
            parts: vec![
                CslDatePart {
                    name: "month".to_string(),
                    formatting: CslFormatting {
                        suffix: Some(" ".to_string()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                CslDatePart {
                    name: "day".to_string(),
                    formatting: CslFormatting {
                        suffix: Some(", ".to_string()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                CslDatePart {
                    name: "year".to_string(),
                    ..Default::default()
                },
            ],
        },
    );
    dates.insert(
        "numeric".to_string(),
        CslLocaleDateDef {
            form: "numeric".to_string(),
            delimiter: None,
            parts: vec![
                CslDatePart {
                    name: "month".to_string(),
                    form: Some("numeric-leading-zeros".to_string()),
                    formatting: CslFormatting {
                        suffix: Some("/".to_string()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                CslDatePart {
                    name: "day".to_string(),
                    form: Some("numeric-leading-zeros".to_string()),
                    formatting: CslFormatting {
                        suffix: Some("/".to_string()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                CslDatePart {
                    name: "year".to_string(),
                    ..Default::default()
                },
            ],
        },
    );

    ResolvedLocale {
        punctuation_in_quote: true,
        limit_day_ordinals_to_day_1: false,
        terms,
        dates,
    }
}

fn builtin_zh_cn_locale() -> ResolvedLocale {
    let mut loc = builtin_en_us_locale();
    loc.punctuation_in_quote = false;
    let mut ins = |name: &str, form: &str, val: &str| {
        loc.terms.insert(
            (name.to_string(), form.to_string()),
            CslTermEntry::same(val),
        );
    };
    ins("and", "long", "和");
    ins("and others", "long", "等");
    ins("et-al", "long", "等");
    ins("anonymous", "long", "佚名");
    ins("anonymous", "short", "佚名");
    ins("no date", "long", "出版年不详");
    ins("no date", "short", "出版年不详");
    ins("in", "long", "见");
    ins("retrieved", "long", "引用");
    ins("from", "long", "于");
    ins("accessed", "long", "引用日期");
    ins("available at", "long", "获取路径");
    ins("page", "long", "页");
    ins("page", "short", "页");
    ins("volume", "long", "卷");
    ins("volume", "short", "卷");
    ins("issue", "long", "期");
    ins("issue", "short", "期");
    ins("edition", "long", "版");
    ins("edition", "short", "版");
    ins("chapter", "long", "章");
    ins("chapter", "short", "章");
    ins("editor", "long", "编");
    ins("editor", "short", "编");
    ins("editor", "verb", "编");
    ins("translator", "long", "译");
    ins("translator", "short", "译");
    ins("translator", "verb", "译");
    ins("open-quote", "long", "\u{201C}");
    ins("close-quote", "long", "\u{201D}");
    ins("page-range-delimiter", "long", "-");
    for idx in 1..=12 {
        let key = format!("month-{idx:02}");
        let m_str = format!("{idx}月");
        ins(&key, "long", &m_str);
        ins(&key, "short", &m_str);
    }
    loc.dates.insert(
        "text".to_string(),
        CslLocaleDateDef {
            form: "text".to_string(),
            delimiter: None,
            parts: vec![
                CslDatePart {
                    name: "year".to_string(),
                    formatting: CslFormatting {
                        suffix: Some("年".to_string()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                CslDatePart {
                    name: "month".to_string(),
                    form: Some("numeric".to_string()),
                    formatting: CslFormatting {
                        suffix: Some("月".to_string()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                CslDatePart {
                    name: "day".to_string(),
                    formatting: CslFormatting {
                        suffix: Some("日".to_string()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ],
        },
    );
    loc.dates.insert(
        "numeric".to_string(),
        CslLocaleDateDef {
            form: "numeric".to_string(),
            delimiter: Some("-".to_string()),
            parts: vec![
                CslDatePart {
                    name: "year".to_string(),
                    ..Default::default()
                },
                CslDatePart {
                    name: "month".to_string(),
                    form: Some("numeric-leading-zeros".to_string()),
                    ..Default::default()
                },
                CslDatePart {
                    name: "day".to_string(),
                    form: Some("numeric-leading-zeros".to_string()),
                    ..Default::default()
                },
            ],
        },
    );
    loc
}

fn resolve_locale(style: &CompiledCslStyle, lang: &str) -> ResolvedLocale {
    let low = lang.trim().to_ascii_lowercase();
    let mut base = if low.starts_with("zh") {
        builtin_zh_cn_locale()
    } else {
        let mut en = builtin_en_us_locale();
        if low.starts_with("en-gb") {
            en.punctuation_in_quote = false;
        }
        en
    };

    let lang_prefix = low.split('-').next().unwrap_or("");
    let apply_def = |base: &mut ResolvedLocale, def: &CslLocaleDef| {
        if let Some(p) = def.punctuation_in_quote {
            base.punctuation_in_quote = p;
        }
        if let Some(l) = def.limit_day_ordinals_to_day_1 {
            base.limit_day_ordinals_to_day_1 = l;
        }
        for (k, v) in &def.terms {
            base.terms.insert(k.clone(), v.clone());
        }
        for (k, v) in &def.dates {
            base.dates.insert(k.clone(), v.clone());
        }
    };

    // Layer order: unqualified <locale>, language-prefix <locale xml:lang="en">, exact <locale xml:lang="en-US">
    for def in &style.locales {
        if def.lang.is_none() {
            apply_def(&mut base, def);
        }
    }
    for def in &style.locales {
        if let Some(ref dl) = def.lang
            && dl.trim().eq_ignore_ascii_case(lang_prefix)
            && !dl.trim().eq_ignore_ascii_case(&low)
        {
            apply_def(&mut base, def);
        }
    }
    for def in &style.locales {
        if let Some(ref dl) = def.lang
            && dl.trim().eq_ignore_ascii_case(&low)
        {
            apply_def(&mut base, def);
        }
    }
    base
}

fn lookup_term<'a>(
    loc: &'a ResolvedLocale,
    name: &str,
    form: &str,
    plural: bool,
) -> Option<&'a str> {
    let candidates: &[&str] = match form {
        "short" => &["short", "long"],
        "verb-short" => &["verb-short", "verb", "short", "long"],
        "verb" => &["verb", "long"],
        "symbol" => &["symbol", "short", "long"],
        _ => &["long"],
    };
    for &f in candidates {
        if let Some(entry) = loc.terms.get(&(name.to_string(), f.to_string())) {
            return Some(if plural {
                entry.multiple.as_str()
            } else {
                entry.single.as_str()
            });
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Item Data Extraction & Name / Date / Number Formatting
// ---------------------------------------------------------------------------

pub(crate) fn contains_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c as u32,
            0x4E00..=0x9FFF
                | 0x3400..=0x4DBF
                | 0x20000..=0x2A6DF
                | 0xF900..=0xFAFF
                | 0x3040..=0x30FF
                | 0xAC00..=0xD7AF
        )
    })
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ParsedPerson {
    pub(crate) family: String,
    pub(crate) given: String,
    pub(crate) dropping_particle: String,
    pub(crate) non_dropping_particle: String,
    pub(crate) suffix: String,
    pub(crate) comma_suffix: bool,
    pub(crate) is_literal: bool,
    pub(crate) is_cjk: bool,
}

impl ParsedPerson {
    pub(crate) fn family_with_ndp(&self) -> String {
        if self.non_dropping_particle.is_empty() {
            self.family.clone()
        } else {
            format!("{} {}", self.non_dropping_particle, self.family)
        }
    }

    pub(crate) fn short_display(&self) -> String {
        if self.is_literal {
            self.family.clone()
        } else if self.is_cjk && !self.given.is_empty() {
            format!("{}{}", self.family, self.given)
        } else {
            self.family_with_ndp()
        }
    }
}

pub(crate) fn parse_persons_from_array(arr: &[Value]) -> Vec<ParsedPerson> {
    arr.iter()
        .filter_map(|a| {
            if let Some(fam) = a
                .get("family")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let raw_given = a
                    .get("given")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or_default();
                let dropping_particle = a
                    .get("dropping-particle")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string();
                let non_dropping_particle = a
                    .get("non-dropping-particle")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string();
                let mut suffix = a
                    .get("suffix")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string();
                let mut comma_suffix = a
                    .get("comma-suffix")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let given = if suffix.is_empty() && raw_given.contains(',') {
                    let (g_opt, s_opt, cs) = parse_zotero_firstname_suffix(raw_given);
                    if let Some(s) = s_opt {
                        suffix = s;
                        comma_suffix = cs;
                        g_opt.unwrap_or_default()
                    } else {
                        raw_given.to_string()
                    }
                } else {
                    raw_given.to_string()
                };
                let is_cjk = contains_cjk(fam) || contains_cjk(&given);
                Some(ParsedPerson {
                    family: fam.to_string(),
                    given,
                    dropping_particle,
                    non_dropping_particle,
                    suffix,
                    comma_suffix,
                    is_literal: false,
                    is_cjk,
                })
            } else {
                let lit = a
                    .get("literal")
                    .and_then(|v| v.as_str())
                    .or_else(|| a.get("name").and_then(|v| v.as_str()))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())?;
                let is_cjk = contains_cjk(&lit);
                Some(ParsedPerson {
                    family: lit,
                    is_literal: true,
                    is_cjk,
                    ..Default::default()
                })
            }
        })
        .collect()
}

fn parse_persons_from_item(item: &Value, var: &str) -> Vec<ParsedPerson> {
    let data = item.get("itemData").unwrap_or(item);
    let Some(arr) = data.get(var).and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    parse_persons_from_array(arr)
}

fn initialize_given_name(given: &str, init_with: &str, hyphenate: bool) -> String {
    let trimmed = given.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let ws_tokens: Vec<&str> = trimmed.split_whitespace().collect();
    for (w_idx, tok) in ws_tokens.iter().enumerate() {
        if w_idx > 0 && !out.is_empty() && !out.ends_with(char::is_whitespace) {
            // Ensure space separator if init_with didn't provide one.
            if !init_with.ends_with(char::is_whitespace) {
                // In CSL, initialize-with="." -> "J.B." (no space), initialize-with=". " -> "J. B."
            }
        }
        let hy_parts: Vec<&str> = tok.split('-').filter(|s| !s.is_empty()).collect();
        for (h_idx, part) in hy_parts.iter().enumerate() {
            let clean = part.trim_matches('.');
            let Some(first) = clean.chars().next() else {
                continue;
            };
            if h_idx > 0 && hyphenate {
                out.push('-');
            }
            for uc in first.to_uppercase() {
                out.push(uc);
            }
            if h_idx + 1 < hy_parts.len() && hyphenate {
                out.push_str(init_with.trim_end());
            } else {
                out.push_str(init_with);
            }
        }
    }
    out.trim_end().to_string()
}

fn apply_name_part_style(
    text: &str,
    part_name: &str,
    name_parts: &[CslNamePart],
    locale: &ResolvedLocale,
) -> String {
    if text.is_empty() {
        return String::new();
    }
    let Some(np) = name_parts.iter().find(|p| p.name == part_name) else {
        return text.to_string();
    };
    let mut s = text.to_string();
    if let Some(tc) = np.text_case {
        s = apply_text_case(&s, tc);
    }
    apply_formatting_inner(&s, &np.formatting, locale, false)
}

#[allow(clippy::too_many_arguments)]
fn format_single_person(
    person: &ParsedPerson,
    idx: usize,
    form: &str,
    sort_order: Option<&str>,
    sort_separator: &str,
    initialize: bool,
    initialize_with: Option<&str>,
    initialize_with_hyphen: bool,
    demote_ndp: DemoteNonDroppingParticle,
    name_parts: &[CslNamePart],
    locale: &ResolvedLocale,
    is_sort_key: bool,
) -> (String, bool) {
    if person.is_literal {
        return (person.family.clone(), false);
    }

    if form == "short" {
        if person.is_cjk && !person.given.is_empty() {
            let fam = apply_name_part_style(&person.family, "family", name_parts, locale);
            let giv = apply_name_part_style(&person.given, "given", name_parts, locale);
            return (format!("{fam}{giv}"), false);
        }
        let fam_raw = if is_sort_key && demote_ndp != DemoteNonDroppingParticle::Never {
            person.family.clone()
        } else {
            person.family_with_ndp()
        };
        return (
            apply_name_part_style(&fam_raw, "family", name_parts, locale),
            false,
        );
    }

    if person.is_cjk {
        let fam = apply_name_part_style(&person.family, "family", name_parts, locale);
        let giv = apply_name_part_style(&person.given, "given", name_parts, locale);
        return (format!("{fam}{giv}"), false);
    }

    let given_str = if person.given.is_empty() {
        String::new()
    } else if initialize && let Some(iw) = initialize_with {
        initialize_given_name(&person.given, iw, initialize_with_hyphen)
    } else {
        person.given.clone()
    };

    let inverted = is_sort_key
        || match sort_order {
            Some("all") => true,
            Some("first") => idx == 0,
            _ => false,
        };

    if inverted {
        let demote = if is_sort_key {
            demote_ndp != DemoteNonDroppingParticle::Never
        } else {
            demote_ndp == DemoteNonDroppingParticle::DisplayAndSort
        };
        let fam_base = if demote {
            person.family.as_str()
        } else {
            &person.family_with_ndp()
        };
        let fam = apply_name_part_style(fam_base, "family", name_parts, locale);

        let mut given_full = String::new();
        if !given_str.is_empty() {
            given_full.push_str(&apply_name_part_style(
                &given_str, "given", name_parts, locale,
            ));
        }
        if !person.dropping_particle.is_empty() {
            if !given_full.is_empty() {
                given_full.push(' ');
            }
            given_full.push_str(&person.dropping_particle);
        }
        if demote && !person.non_dropping_particle.is_empty() {
            if !given_full.is_empty() {
                given_full.push(' ');
            }
            given_full.push_str(&person.non_dropping_particle);
        }

        let mut out = fam;
        if !given_full.is_empty() {
            out.push_str(sort_separator);
            out.push_str(&given_full);
        }
        if !person.suffix.is_empty() {
            out.push_str(sort_separator);
            out.push_str(&person.suffix);
        }
        (out, true)
    } else {
        let mut parts = Vec::new();
        if !given_str.is_empty() {
            parts.push(apply_name_part_style(
                &given_str, "given", name_parts, locale,
            ));
        }
        if !person.dropping_particle.is_empty() {
            parts.push(person.dropping_particle.clone());
        }
        let fam_with_ndp = person.family_with_ndp();
        parts.push(apply_name_part_style(
            &fam_with_ndp,
            "family",
            name_parts,
            locale,
        ));
        let mut out = parts.join(" ");
        if !person.suffix.is_empty() {
            if person.comma_suffix {
                out.push_str(", ");
            } else {
                out.push(' ');
            }
            out.push_str(&person.suffix);
        }
        (out, false)
    }
}

#[allow(clippy::too_many_arguments)]
fn format_name_list(
    persons: &[ParsedPerson],
    name_cfg: &CslName,
    et_al_cfg: Option<&CslEtAl>,
    inheritable: &CslInheritableOptions,
    demote_ndp: DemoteNonDroppingParticle,
    initialize_with_hyphen: bool,
    locale: &ResolvedLocale,
    is_subsequent: bool,
    et_al_use_first_override: Option<usize>,
    is_sort_key: bool,
) -> (String, usize) {
    if persons.is_empty() {
        return (String::new(), 0);
    }
    let opts = name_cfg.inheritable.merged_over(inheritable);
    let form = opts.name_form.as_deref().unwrap_or("long");
    let sort_order = opts.name_as_sort_order.as_deref();
    let sort_separator = opts.sort_separator.as_deref().unwrap_or(", ");
    let initialize = opts.initialize.unwrap_or(true);
    let initialize_with = opts.initialize_with.as_deref();
    let name_delimiter = opts.name_delimiter.as_deref().unwrap_or(", ");
    let and_mode = opts.and.as_deref();
    let delim_last = opts
        .delimiter_precedes_last
        .as_deref()
        .unwrap_or("contextual");
    let delim_et_al = opts
        .delimiter_precedes_et_al
        .as_deref()
        .unwrap_or("contextual");

    let (eff_min, eff_first) = if is_subsequent
        && (opts.et_al_subsequent_min.is_some() || opts.et_al_subsequent_use_first.is_some())
    {
        (
            opts.et_al_subsequent_min.or(opts.et_al_min),
            opts.et_al_subsequent_use_first.or(opts.et_al_use_first),
        )
    } else {
        (opts.et_al_min, opts.et_al_use_first)
    };

    let mut truncated = false;
    let mut use_last = false;
    let show_count = if let Some(ov) = et_al_use_first_override {
        if let Some(min_n) = eff_min
            && persons.len() < min_n
        {
            persons.len()
        } else if ov < persons.len() {
            truncated = true;
            ov.max(1)
        } else {
            persons.len()
        }
    } else if let Some(min_n) = eff_min
        && persons.len() >= min_n
    {
        let first_n = eff_first.unwrap_or(1).max(1).min(persons.len());
        if first_n < persons.len() {
            truncated = true;
            if opts.et_al_use_last.unwrap_or(false) && first_n + 1 < persons.len() {
                use_last = true;
            }
            first_n
        } else {
            persons.len()
        }
    } else {
        persons.len()
    };

    if form == "count" {
        return (show_count.to_string(), show_count);
    }

    let mut formatted: Vec<(String, bool)> = Vec::with_capacity(show_count + 1);
    for (idx, p) in persons[..show_count].iter().enumerate() {
        formatted.push(format_single_person(
            p,
            idx,
            form,
            sort_order,
            sort_separator,
            initialize,
            initialize_with,
            initialize_with_hyphen,
            demote_ndp,
            &name_cfg.name_parts,
            locale,
            is_sort_key,
        ));
    }

    if truncated && use_last {
        let (last_str, _) = format_single_person(
            &persons[persons.len() - 1],
            persons.len() - 1,
            form,
            sort_order,
            sort_separator,
            initialize,
            initialize_with,
            initialize_with_hyphen,
            demote_ndp,
            &name_cfg.name_parts,
            locale,
            is_sort_key,
        );
        let head: Vec<&str> = formatted.iter().map(|(s, _)| s.as_str()).collect();
        let joined = format!(
            "{}{name_delimiter}\u{2026} {last_str}",
            head.join(name_delimiter)
        );
        return (
            apply_formatting_inner(&joined, &name_cfg.formatting, locale, false),
            show_count + 1,
        );
    }

    if truncated {
        let et_al_term_name = et_al_cfg
            .and_then(|ea| ea.term.as_deref())
            .unwrap_or("et-al");
        let et_al_raw = lookup_term(locale, et_al_term_name, "long", false).unwrap_or("et al.");
        let et_al_fmt = if let Some(ea) = et_al_cfg {
            apply_formatting_inner(et_al_raw, &ea.formatting, locale, false)
        } else {
            et_al_raw.to_string()
        };
        let last_inverted = formatted.last().is_some_and(|(_, inv)| *inv);
        let use_delim = match delim_et_al {
            "always" => true,
            "never" => false,
            "after-inverted-name" => last_inverted,
            _ => formatted.len() >= 2, // "contextual"
        };
        let head: Vec<&str> = formatted.iter().map(|(s, _)| s.as_str()).collect();
        let mut out = head.join(name_delimiter);
        if use_delim {
            out.push_str(name_delimiter);
        } else {
            out.push(' ');
        }
        out.push_str(&et_al_fmt);
        return (
            apply_formatting_inner(&out, &name_cfg.formatting, locale, false),
            show_count,
        );
    }

    let joined = if formatted.len() == 1 {
        formatted[0].0.clone()
    } else if let Some(and_kind) = and_mode {
        let and_str = if and_kind.eq_ignore_ascii_case("symbol") {
            "&"
        } else {
            lookup_term(locale, "and", "long", false).unwrap_or("and")
        };
        let prev_inverted = formatted[formatted.len() - 2].1;
        let use_delim_before_and = match delim_last {
            "always" => true,
            "never" => false,
            "after-inverted-name" => prev_inverted,
            _ => formatted.len() >= 3, // "contextual"
        };
        let prefix_part: Vec<&str> = formatted[..formatted.len() - 1]
            .iter()
            .map(|(s, _)| s.as_str())
            .collect();
        let mut out = prefix_part.join(name_delimiter);
        if use_delim_before_and {
            out.push_str(name_delimiter);
        } else {
            out.push(' ');
        }
        out.push_str(and_str);
        out.push(' ');
        out.push_str(&formatted[formatted.len() - 1].0);
        out
    } else {
        let all: Vec<&str> = formatted.iter().map(|(s, _)| s.as_str()).collect();
        all.join(name_delimiter)
    };

    (
        apply_formatting_inner(&joined, &name_cfg.formatting, locale, false),
        formatted.len(),
    )
}

// ---------------------------------------------------------------------------
// Date Parsing & Formatting
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct ParsedCslDate {
    start: Vec<i32>,
    end: Option<Vec<i32>>,
    season: Option<u8>,
    literal: Option<String>,
    circa: bool,
}

impl ParsedCslDate {
    fn is_empty(&self) -> bool {
        self.start.is_empty() && self.season.is_none() && self.literal.is_none()
    }

    fn sort_tuple(&self) -> Option<(i32, i32, i32, &str)> {
        let y = self.start.first().copied()?;
        let m = self.start.get(1).copied().unwrap_or(0);
        let d = self.start.get(2).copied().unwrap_or(0);
        let lit = self.literal.as_deref().unwrap_or("");
        Some((y, m, d, lit))
    }
}

fn is_csl_date_variable(var: &str) -> bool {
    matches!(
        var,
        "issued" | "accessed" | "original-date" | "event-date" | "submitted" | "container"
    )
}

fn compare_csl_dates_for_sort(
    da: &ParsedCslDate,
    db: &ParsedCslDate,
    descending: bool,
) -> std::cmp::Ordering {
    match (da.sort_tuple(), db.sort_tuple()) {
        (Some(ta), Some(tb)) => {
            if descending {
                tb.cmp(&ta)
            } else {
                ta.cmp(&tb)
            }
        }
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => {
            let la = da.literal.as_deref().unwrap_or("").trim();
            let lb = db.literal.as_deref().unwrap_or("").trim();
            match (la.is_empty(), lb.is_empty()) {
                (true, true) => std::cmp::Ordering::Equal,
                (true, false) => std::cmp::Ordering::Greater,
                (false, true) => std::cmp::Ordering::Less,
                (false, false) => {
                    let ca = la.to_ascii_lowercase();
                    let cb = lb.to_ascii_lowercase();
                    if descending { cb.cmp(&ca) } else { ca.cmp(&cb) }
                }
            }
        }
    }
}

fn parse_date_part_vec(arr: &[Value]) -> Vec<i32> {
    arr.iter()
        .filter_map(|v| match v {
            Value::Number(n) => n.as_i64().map(|x| x as i32),
            Value::String(s) => s.trim().parse::<i32>().ok(),
            _ => None,
        })
        .collect()
}

fn parse_raw_date_string(raw: &str) -> ParsedCslDate {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ParsedCslDate::default();
    }
    let parts: Vec<&str> = trimmed.split('-').collect();
    if !parts.is_empty()
        && parts.len() <= 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    {
        let nums: Vec<i32> = parts.iter().filter_map(|p| p.parse::<i32>().ok()).collect();
        if !nums.is_empty() {
            return ParsedCslDate {
                start: nums,
                ..Default::default()
            };
        }
    }
    ParsedCslDate {
        literal: Some(trimmed.to_string()),
        ..Default::default()
    }
}

fn parse_csl_date(item: &Value, var: &str) -> ParsedCslDate {
    let data = item.get("itemData").unwrap_or(item);
    let Some(val) = data.get(var) else {
        if var == "issued"
            && let Some(y) = data.get("year")
        {
            match y {
                Value::Number(n) => {
                    if let Some(yi) = n.as_i64() {
                        return ParsedCslDate {
                            start: vec![yi as i32],
                            ..Default::default()
                        };
                    }
                }
                Value::String(s) => return parse_raw_date_string(s),
                _ => {}
            }
        }
        return ParsedCslDate::default();
    };

    if let Some(s) = val.as_str() {
        return parse_raw_date_string(s);
    }
    if let Some(n) = val.as_i64() {
        return ParsedCslDate {
            start: vec![n as i32],
            ..Default::default()
        };
    }

    let circa = val.get("circa").is_some_and(|c| {
        c.as_bool().unwrap_or(false) || c.as_i64() == Some(1) || c.as_str() == Some("1")
    });
    let season = val.get("season").and_then(|s| match s {
        Value::Number(n) => n.as_u64().map(|x| x as u8),
        Value::String(st) => st.trim().parse::<u8>().ok(),
        _ => None,
    });

    let mut parsed = ParsedCslDate {
        circa,
        season,
        ..Default::default()
    };

    if let Some(dp) = val.get("date-parts").and_then(|v| v.as_array()) {
        if let Some(first) = dp.first().and_then(|v| v.as_array()) {
            parsed.start = parse_date_part_vec(first);
        }
        if let Some(second) = dp.get(1).and_then(|v| v.as_array()) {
            let end_vec = parse_date_part_vec(second);
            if !end_vec.is_empty() {
                parsed.end = Some(end_vec);
            }
        }
    }

    if parsed.start.is_empty()
        && let Some(raw_or_lit) = val
            .get("raw")
            .or_else(|| val.get("literal"))
            .and_then(|v| v.as_str())
    {
        let mut r = parse_raw_date_string(raw_or_lit);
        r.circa = circa;
        if r.season.is_none() {
            r.season = season;
        }
        return r;
    }

    parsed
}

fn format_ordinal(num: i32, locale: &ResolvedLocale, long: bool) -> String {
    let abs = num.unsigned_abs();
    if long && (1..=10).contains(&abs) {
        let key = format!("long-ordinal-{abs:02}");
        if let Some(t) = lookup_term(locale, &key, "long", false) {
            return t.to_string();
        }
    }
    let key2 = format!("ordinal-{:02}", abs % 100);
    let key1 = format!("ordinal-{:02}", abs % 10);
    let suffix = lookup_term(locale, &key2, "long", false)
        .or_else(|| {
            if matches!(abs % 100, 11..=13) {
                None
            } else {
                lookup_term(locale, &key1, "long", false)
            }
        })
        .or_else(|| lookup_term(locale, "ordinal", "long", false))
        .unwrap_or("");
    format!("{num}{suffix}")
}

fn format_roman(mut num: u32) -> String {
    if num == 0 {
        return "0".to_string();
    }
    const TABLE: &[(u32, &str)] = &[
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut out = String::new();
    for &(val, sym) in TABLE {
        while num >= val {
            out.push_str(sym);
            num -= val;
        }
    }
    out
}

fn render_date_part_value(
    part: &CslDatePart,
    nums: &[i32],
    season: Option<u8>,
    locale: &ResolvedLocale,
    year_suffix: Option<&str>,
) -> String {
    let raw = match part.name.as_str() {
        "year" => {
            let Some(&y) = nums.first() else {
                return String::new();
            };
            let mut s = match part.form.as_deref() {
                Some("short") => format!("{:02}", y.abs() % 100),
                _ => y.to_string(),
            };
            if let Some(ys) = year_suffix {
                s.push_str(ys);
            }
            s
        }
        "month" => {
            if let Some(&m) = nums.get(1) {
                if !(1..=12).contains(&m) {
                    return String::new();
                }
                match part.form.as_deref() {
                    Some("numeric") => m.to_string(),
                    Some("numeric-leading-zeros") => format!("{m:02}"),
                    Some("short") => {
                        let key = format!("month-{m:02}");
                        lookup_term(locale, &key, "short", false)
                            .unwrap_or("")
                            .to_string()
                    }
                    _ => {
                        let key = format!("month-{m:02}");
                        lookup_term(locale, &key, "long", false)
                            .unwrap_or("")
                            .to_string()
                    }
                }
            } else if let Some(s) = season {
                let key = format!("season-{s:02}");
                lookup_term(locale, &key, "long", false)
                    .unwrap_or("")
                    .to_string()
            } else {
                String::new()
            }
        }
        "day" => {
            let Some(&d) = nums.get(2) else {
                return String::new();
            };
            match part.form.as_deref() {
                Some("numeric-leading-zeros") => format!("{d:02}"),
                Some("ordinal") => {
                    if locale.limit_day_ordinals_to_day_1 && d != 1 {
                        d.to_string()
                    } else {
                        format_ordinal(d, locale, false)
                    }
                }
                _ => d.to_string(),
            }
        }
        _ => String::new(),
    };
    if raw.is_empty() {
        return String::new();
    }
    let mut s = if part.strip_periods {
        raw.replace('.', "")
    } else {
        raw
    };
    if let Some(tc) = part.text_case {
        s = apply_text_case(&s, tc);
    }
    s
}

fn render_csl_date(
    date_node: &CslDate,
    parsed: &ParsedCslDate,
    locale: &ResolvedLocale,
    year_suffix: Option<&str>,
) -> String {
    if parsed.is_empty() {
        return String::new();
    }
    if let Some(ref lit) = parsed.literal {
        let mut s = lit.clone();
        if let Some(ys) = year_suffix {
            s.push_str(ys);
        }
        if let Some(tc) = date_node.text_case {
            s = apply_text_case(&s, tc);
        }
        return apply_formatting_inner(&s, &date_node.formatting, locale, false);
    }

    let (eff_parts, eff_delim): (Vec<CslDatePart>, Option<String>) =
        if let Some(ref form) = date_node.form {
            let mut base_parts = locale
                .dates
                .get(form)
                .map(|d| d.parts.clone())
                .unwrap_or_default();
            let base_delim = locale.dates.get(form).and_then(|d| d.delimiter.clone());
            let allowed = date_node.date_parts.as_deref().unwrap_or("year-month-day");
            base_parts.retain(|p| match allowed {
                "year" => p.name == "year",
                "year-month" => p.name == "year" || p.name == "month",
                _ => true,
            });
            // Apply child <date-part> overrides from date_node.parts.
            for ov in &date_node.parts {
                if let Some(existing) = base_parts.iter_mut().find(|p| p.name == ov.name) {
                    if ov.form.is_some() {
                        existing.form = ov.form.clone();
                    }
                    if ov.range_delimiter.is_some() {
                        existing.range_delimiter = ov.range_delimiter.clone();
                    }
                    if ov.strip_periods {
                        existing.strip_periods = true;
                    }
                    if ov.text_case.is_some() {
                        existing.text_case = ov.text_case;
                    }
                    if ov.formatting.prefix.is_some() {
                        existing.formatting.prefix = ov.formatting.prefix.clone();
                    }
                    if ov.formatting.suffix.is_some() {
                        existing.formatting.suffix = ov.formatting.suffix.clone();
                    }
                    if ov.formatting.font_style.is_some() {
                        existing.formatting.font_style = ov.formatting.font_style.clone();
                    }
                    if ov.formatting.font_weight.is_some() {
                        existing.formatting.font_weight = ov.formatting.font_weight.clone();
                    }
                }
            }
            (
                base_parts,
                date_node.formatting.delimiter.clone().or(base_delim),
            )
        } else {
            (
                date_node.parts.clone(),
                date_node.formatting.delimiter.clone(),
            )
        };

    // Determine whether this date has a single number range on the differing part.
    let mut rendered_parts: Vec<(String, String)> = Vec::new();
    let mut attached_year_suffix = false;

    for part in &eff_parts {
        let ys_for_part = if part.name == "year" && !attached_year_suffix {
            attached_year_suffix = true;
            year_suffix
        } else {
            None
        };
        let v_start = render_date_part_value(
            part,
            &parsed.start,
            parsed.season,
            locale,
            if parsed.end.is_none() {
                ys_for_part
            } else {
                None
            },
        );
        if v_start.is_empty() {
            continue;
        }
        let val = if let Some(ref end_nums) = parsed.end {
            let v_end = render_date_part_value(part, end_nums, None, locale, ys_for_part);
            if !v_end.is_empty() && v_end != v_start {
                let rdelim = part.range_delimiter.as_deref().unwrap_or("\u{2013}");
                format!("{v_start}{rdelim}{v_end}")
            } else {
                v_start
            }
        } else {
            v_start
        };
        let formatted_part = apply_formatting_inner(&val, &part.formatting, locale, false);
        rendered_parts.push((part.name.clone(), formatted_part));
    }

    if rendered_parts.is_empty() {
        return String::new();
    }

    // If delimiter is set, join with delimiter; otherwise concatenate, stripping trailing separator
    // when the final rendered part was dropped (e.g., missing day after month ", ").
    let mut joined = if let Some(ref d) = eff_delim {
        let strs: Vec<&str> = rendered_parts.iter().map(|(_, s)| s.as_str()).collect();
        strs.join(d)
    } else {
        let mut out = String::new();
        for (idx, (_, s)) in rendered_parts.iter().enumerate() {
            if idx + 1 == rendered_parts.len() && date_node.form.is_some() {
                // In localized date formats, avoid dangling ", " or " " when last part (e.g. year) ends or when day was omitted before year.
                out.push_str(s);
            } else {
                out.push_str(s);
            }
        }
        out
    };
    if let Some(tc) = date_node.text_case {
        joined = apply_text_case(&joined, tc);
    }
    apply_formatting_inner(&joined, &date_node.formatting, locale, false)
}

// ---------------------------------------------------------------------------
// Text Case, Page Range, Formatting Helpers
// ---------------------------------------------------------------------------

enum CaseSegment<'a> {
    Text(&'a str),
    Tag(&'a str),
    Nocase { raw: &'a str, inner_plain: String },
}

enum WordPiece<'a> {
    Text(&'a str),
    Tag(&'a str),
    Nocase { raw: &'a str, inner_plain: String },
}

struct CaseWord<'a> {
    pieces: Vec<WordPiece<'a>>,
    trailing_ws: &'a str,
    has_content: bool,
}

impl<'a> CaseWord<'a> {
    fn plain_text(&self) -> String {
        let mut out = String::new();
        for p in &self.pieces {
            match p {
                WordPiece::Text(s) => out.push_str(s),
                WordPiece::Nocase { inner_plain, .. } => out.push_str(inner_plain),
                WordPiece::Tag(_) => {}
            }
        }
        out
    }
}

fn tokenize_case_segments(input: &str) -> Vec<CaseSegment<'_>> {
    let mut segs = Vec::new();
    let mut pos = 0usize;
    let bytes = input.as_bytes();
    while pos < input.len() {
        let rest = &input[pos..];
        if rest.starts_with("<span")
            && rest[5..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_whitespace() || c == '>')
            && let Some(gt) = rest.find('>')
            && rest[..gt].to_ascii_lowercase().contains("nocase")
            && let Some(close) = rest[gt..].find("</span>")
        {
            let end = gt + close + "</span>".len();
            let inner_plain = strip_csl_inline_html(&rest[gt + 1..gt + close]);
            segs.push(CaseSegment::Nocase {
                raw: &rest[..end],
                inner_plain,
            });
            pos += end;
            continue;
        }
        if bytes[pos] == b'<'
            && let Some(rel_end) = rest.find('>')
            && rest[1..rel_end]
                .trim()
                .trim_start_matches('/')
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
        {
            segs.push(CaseSegment::Tag(&rest[..rel_end + 1]));
            pos += rel_end + 1;
            continue;
        }
        let first_len = rest.chars().next().map_or(0, char::len_utf8);
        let next_tag = rest
            .get(first_len..)
            .and_then(|s| s.find('<'))
            .map(|rel| pos + first_len + rel)
            .unwrap_or(input.len());
        segs.push(CaseSegment::Text(&input[pos..next_tag]));
        pos = next_tag;
    }
    segs
}

fn split_segments_into_words<'a>(segments: Vec<CaseSegment<'a>>) -> Vec<CaseWord<'a>> {
    let mut words: Vec<CaseWord<'a>> = Vec::new();
    let mut cur_pieces: Vec<WordPiece<'a>> = Vec::new();
    let mut cur_has_content = false;

    for seg in segments {
        match seg {
            CaseSegment::Tag(t) => {
                cur_pieces.push(WordPiece::Tag(t));
            }
            CaseSegment::Nocase { raw, inner_plain } => {
                if !inner_plain.is_empty() {
                    cur_has_content = true;
                }
                cur_pieces.push(WordPiece::Nocase { raw, inner_plain });
            }
            CaseSegment::Text(s) => {
                let mut offset = 0usize;
                while offset < s.len() {
                    let sub = &s[offset..];
                    if let Some(ws_rel) = sub.find(char::is_whitespace) {
                        if ws_rel > 0 {
                            cur_pieces.push(WordPiece::Text(&sub[..ws_rel]));
                            cur_has_content = true;
                        }
                        let after_non_ws = &sub[ws_rel..];
                        let ws_len = after_non_ws
                            .char_indices()
                            .find(|&(_, c)| !c.is_whitespace())
                            .map(|(i, _)| i)
                            .unwrap_or(after_non_ws.len());
                        words.push(CaseWord {
                            pieces: std::mem::take(&mut cur_pieces),
                            trailing_ws: &after_non_ws[..ws_len],
                            has_content: std::mem::take(&mut cur_has_content),
                        });
                        offset += ws_rel + ws_len;
                    } else {
                        cur_pieces.push(WordPiece::Text(sub));
                        cur_has_content = true;
                        break;
                    }
                }
            }
        }
    }

    if !cur_pieces.is_empty() {
        words.push(CaseWord {
            pieces: cur_pieces,
            trailing_ws: "",
            has_content: cur_has_content,
        });
    }
    words
}

fn push_title_cased_piece(out: &mut String, s: &str, cap_next: &mut bool) {
    for ch in s.chars() {
        if ch.is_alphabetic() {
            if *cap_next {
                for uc in ch.to_uppercase() {
                    out.push(uc);
                }
                *cap_next = false;
            } else {
                for lc in ch.to_lowercase() {
                    out.push(lc);
                }
            }
        } else {
            if ch == '-' {
                *cap_next = true;
            }
            out.push(ch);
        }
    }
}

fn apply_text_case(input: &str, case: TextCase) -> String {
    let segments = tokenize_case_segments(input);
    match case {
        TextCase::Lowercase => {
            let mut out = String::with_capacity(input.len());
            for seg in segments {
                match seg {
                    CaseSegment::Text(s) => out.push_str(&s.to_lowercase()),
                    CaseSegment::Tag(t) => out.push_str(t),
                    CaseSegment::Nocase { raw, .. } => out.push_str(raw),
                }
            }
            out
        }
        TextCase::Uppercase => {
            let mut out = String::with_capacity(input.len());
            for seg in segments {
                match seg {
                    CaseSegment::Text(s) => out.push_str(&s.to_uppercase()),
                    CaseSegment::Tag(t) => out.push_str(t),
                    CaseSegment::Nocase { raw, .. } => out.push_str(raw),
                }
            }
            out
        }
        TextCase::CapitalizeFirst => {
            let mut out = String::with_capacity(input.len());
            let mut is_first_word = true;
            for seg in segments {
                match seg {
                    CaseSegment::Tag(t) => out.push_str(t),
                    CaseSegment::Nocase { raw, inner_plain } => {
                        out.push_str(raw);
                        if inner_plain.chars().any(char::is_alphabetic) {
                            is_first_word = false;
                        }
                    }
                    CaseSegment::Text(s) => {
                        for ch in s.chars() {
                            if is_first_word && ch.is_alphabetic() {
                                for uc in ch.to_uppercase() {
                                    out.push(uc);
                                }
                                is_first_word = false;
                            } else {
                                if ch.is_alphabetic() {
                                    is_first_word = false;
                                }
                                out.push(ch);
                            }
                        }
                    }
                }
            }
            out
        }
        TextCase::CapitalizeAll => {
            let mut out = String::with_capacity(input.len());
            let mut prev_sep = true;
            for seg in segments {
                match seg {
                    CaseSegment::Tag(t) => out.push_str(t),
                    CaseSegment::Nocase { raw, inner_plain } => {
                        out.push_str(raw);
                        if let Some(last) = inner_plain.chars().next_back() {
                            prev_sep = last.is_whitespace() || last == '-';
                        }
                    }
                    CaseSegment::Text(s) => {
                        for ch in s.chars() {
                            if ch.is_alphabetic() {
                                if prev_sep {
                                    for uc in ch.to_uppercase() {
                                        out.push(uc);
                                    }
                                } else {
                                    out.push(ch);
                                }
                                prev_sep = false;
                            } else {
                                prev_sep = ch.is_whitespace() || ch == '-';
                                out.push(ch);
                            }
                        }
                    }
                }
            }
            out
        }
        TextCase::Sentence => {
            let words = split_segments_into_words(segments);
            let mut out = String::with_capacity(input.len());
            let mut is_first_word = true;
            for w in words {
                if !w.has_content {
                    for p in &w.pieces {
                        if let WordPiece::Tag(t) = p {
                            out.push_str(t);
                        }
                    }
                    out.push_str(w.trailing_ws);
                    continue;
                }
                let word_plain = w.plain_text();
                let alpha_count = word_plain.chars().filter(|c| c.is_alphabetic()).count();
                let all_upper = alpha_count >= 2
                    && word_plain
                        .chars()
                        .filter(|c| c.is_alphabetic())
                        .all(char::is_uppercase);
                if is_first_word {
                    is_first_word = false;
                    let starts_with_nocase = matches!(
                        w.pieces.iter().find(|p| !matches!(p, WordPiece::Tag(_))),
                        Some(WordPiece::Nocase { .. })
                    );
                    if all_upper {
                        for p in &w.pieces {
                            match p {
                                WordPiece::Text(t) | WordPiece::Tag(t) => out.push_str(t),
                                WordPiece::Nocase { raw, .. } => out.push_str(raw),
                            }
                        }
                    } else if starts_with_nocase {
                        for p in &w.pieces {
                            match p {
                                WordPiece::Tag(t) => out.push_str(t),
                                WordPiece::Nocase { raw, .. } => out.push_str(raw),
                                WordPiece::Text(t) => out.push_str(&t.to_lowercase()),
                            }
                        }
                    } else {
                        let mut first_char_done = false;
                        for p in &w.pieces {
                            match p {
                                WordPiece::Tag(t) => out.push_str(t),
                                WordPiece::Nocase { raw, .. } => {
                                    out.push_str(raw);
                                    first_char_done = true;
                                }
                                WordPiece::Text(t) => {
                                    for ch in t.chars() {
                                        if !first_char_done {
                                            for uc in ch.to_uppercase() {
                                                out.push(uc);
                                            }
                                            first_char_done = true;
                                        } else {
                                            for lc in ch.to_lowercase() {
                                                out.push(lc);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    for p in &w.pieces {
                        match p {
                            WordPiece::Tag(t) => out.push_str(t),
                            WordPiece::Nocase { raw, .. } => out.push_str(raw),
                            WordPiece::Text(t) => {
                                let t_alpha = t.chars().filter(|c| c.is_alphabetic()).count();
                                let t_all_upper = t_alpha >= 2
                                    && t.chars()
                                        .filter(|c| c.is_alphabetic())
                                        .all(char::is_uppercase);
                                if t_all_upper || t.chars().skip(1).any(char::is_uppercase) {
                                    out.push_str(t);
                                } else {
                                    out.push_str(&t.to_lowercase());
                                }
                            }
                        }
                    }
                }
                out.push_str(w.trailing_ws);
            }
            out
        }
        TextCase::Title => {
            const STOP_WORDS: &[&str] = &[
                "a", "an", "and", "as", "at", "but", "by", "down", "for", "from", "in", "into",
                "nor", "of", "on", "onto", "or", "over", "so", "the", "till", "to", "up", "via",
                "with", "yet",
            ];
            let words = split_segments_into_words(segments);
            let last_content_idx = words.iter().rposition(|w| w.has_content);
            let mut out = String::with_capacity(input.len());
            let mut is_first = true;
            let mut after_colon = false;
            for (idx, w) in words.iter().enumerate() {
                if !w.has_content {
                    for p in &w.pieces {
                        if let WordPiece::Tag(t) = p {
                            out.push_str(t);
                        }
                    }
                    out.push_str(w.trailing_ws);
                    continue;
                }
                let word_plain = w.plain_text();
                let lower = word_plain.to_ascii_lowercase();
                let core = lower.trim_matches(|c: char| !c.is_alphanumeric());
                let is_boundary = is_first || Some(idx) == last_content_idx || after_colon;
                let has_nocase = w
                    .pieces
                    .iter()
                    .any(|p| matches!(p, WordPiece::Nocase { .. }));
                let word_internal_upper =
                    !has_nocase && word_plain.chars().skip(1).any(char::is_uppercase);

                if word_internal_upper {
                    for p in &w.pieces {
                        match p {
                            WordPiece::Text(t) | WordPiece::Tag(t) => out.push_str(t),
                            WordPiece::Nocase { raw, .. } => out.push_str(raw),
                        }
                    }
                } else if !is_boundary && STOP_WORDS.contains(&core) {
                    for p in &w.pieces {
                        match p {
                            WordPiece::Tag(t) => out.push_str(t),
                            WordPiece::Nocase { raw, .. } => out.push_str(raw),
                            WordPiece::Text(t) => out.push_str(&t.to_lowercase()),
                        }
                    }
                } else {
                    let mut cap_next = true;
                    for p in &w.pieces {
                        match p {
                            WordPiece::Tag(t) => out.push_str(t),
                            WordPiece::Nocase { raw, inner_plain } => {
                                out.push_str(raw);
                                cap_next = inner_plain.ends_with('-');
                            }
                            WordPiece::Text(t) => {
                                if t.chars().skip(1).any(char::is_uppercase) {
                                    out.push_str(t);
                                    cap_next = t.ends_with('-');
                                } else {
                                    push_title_cased_piece(&mut out, t, &mut cap_next);
                                }
                            }
                        }
                    }
                }
                is_first = false;
                after_colon = word_plain.ends_with(':')
                    || word_plain.ends_with('\u{2014}')
                    || word_plain.ends_with('\u{2013}');
                out.push_str(w.trailing_ws);
            }
            out
        }
    }
}

fn format_page_range(raw: &str, fmt: Option<PageRangeFormat>, delim: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let Some((left_raw, right_raw)) = trimmed
        .split_once('\u{2013}')
        .or_else(|| trimmed.split_once("--"))
        .or_else(|| trimmed.split_once('-'))
    else {
        return trimmed.to_string();
    };
    let left = left_raw.trim();
    let right = right_raw.trim();
    if left.is_empty()
        || right.is_empty()
        || !left.bytes().all(|b| b.is_ascii_digit())
        || !right.bytes().all(|b| b.is_ascii_digit())
    {
        return trimmed.to_string();
    }

    // Expand abbreviated right side first (e.g. 1234-39 -> 1234, 1239).
    let full_right = if right.len() < left.len() {
        format!("{}{}", &left[..left.len() - right.len()], right)
    } else {
        right.to_string()
    };

    let Some(format) = fmt else {
        return format!("{left}{delim}{right}");
    };
    match format {
        PageRangeFormat::Expanded => format!("{left}{delim}{full_right}"),
        PageRangeFormat::Minimal => {
            let mut common = 0usize;
            for (a, b) in left.bytes().zip(full_right.bytes()) {
                if a == b && common + 1 < full_right.len() {
                    common += 1;
                } else {
                    break;
                }
            }
            format!("{left}{delim}{}", &full_right[common..])
        }
        PageRangeFormat::MinimalTwo => {
            let mut common = 0usize;
            for (a, b) in left.bytes().zip(full_right.bytes()) {
                if a == b && full_right.len() - (common + 1) >= 2 {
                    common += 1;
                } else {
                    break;
                }
            }
            format!("{left}{delim}{}", &full_right[common..])
        }
        PageRangeFormat::Chicago | PageRangeFormat::Chicago15 | PageRangeFormat::Chicago16 => {
            let Ok(start_n) = left.parse::<u64>() else {
                return format!("{left}{delim}{full_right}");
            };
            if start_n < 100 || start_n % 100 == 0 || left.len() != full_right.len() {
                format!("{left}{delim}{full_right}")
            } else if (1..=9).contains(&(start_n % 100)) {
                let mut common = 0usize;
                for (a, b) in left.bytes().zip(full_right.bytes()) {
                    if a == b && common + 1 < full_right.len() {
                        common += 1;
                    } else {
                        break;
                    }
                }
                format!("{left}{delim}{}", &full_right[common..])
            } else {
                let mut common = 0usize;
                for (a, b) in left.bytes().zip(full_right.bytes()) {
                    if a == b && full_right.len() - (common + 1) >= 2 {
                        common += 1;
                    } else {
                        break;
                    }
                }
                format!("{left}{delim}{}", &full_right[common..])
            }
        }
    }
}

fn last_visible_char(s: &str) -> Option<char> {
    let mut trimmed = s;
    loop {
        if trimmed.ends_with('>')
            && let Some(open) = trimmed.rfind('<')
            && trimmed[open + 1..].starts_with('/')
        {
            trimmed = &trimmed[..open];
            continue;
        }
        break;
    }
    trimmed.chars().next_back()
}

fn first_visible_char(s: &str) -> Option<(char, usize)> {
    let mut idx = 0usize;
    while idx < s.len() {
        if s.as_bytes()[idx] == b'<'
            && let Some(close) = s[idx..].find('>')
            && s[idx + 1..idx + close]
                .trim()
                .trim_start_matches('/')
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
        {
            idx += close + 1;
            continue;
        }
        return s[idx..].chars().next().map(|ch| (ch, idx));
    }
    None
}

fn append_clean_affix(buf: &mut String, piece: &str) {
    if piece.is_empty() {
        return;
    }
    if let (Some(prev), Some((next, next_byte_idx))) =
        (last_visible_char(buf), first_visible_char(piece))
    {
        let dup_punct = matches!(prev, '.' | ',' | ';' | ':') && prev == next;
        let is_ellipsis = prev == '.' && piece[next_byte_idx..].starts_with("..");
        if dup_punct && !is_ellipsis {
            let skip = next_byte_idx + next.len_utf8();
            buf.push_str(&piece[..next_byte_idx]);
            buf.push_str(&piece[skip..]);
            return;
        }
    }
    buf.push_str(piece);
}

fn apply_formatting_inner(
    inner: &str,
    fmt: &CslFormatting,
    _locale: &ResolvedLocale,
    omit_sup: bool,
) -> String {
    if inner.is_empty() {
        return String::new();
    }
    let mut styled = inner.to_string();
    match fmt.font_style.as_deref() {
        Some("italic") | Some("oblique") => styled = format!("<i>{styled}</i>"),
        Some("normal") => styled = format!(r#"<span style="font-style:normal">{styled}</span>"#),
        _ => {}
    }
    match fmt.font_weight.as_deref() {
        Some("bold") => styled = format!("<b>{styled}</b>"),
        Some("normal") => styled = format!(r#"<span style="font-weight:normal">{styled}</span>"#),
        _ => {}
    }
    match fmt.font_variant.as_deref() {
        Some("small-caps") => styled = format!("<sc>{styled}</sc>"),
        Some("normal") => styled = format!(r#"<span style="font-variant:normal">{styled}</span>"#),
        _ => {}
    }
    match fmt.vertical_align.as_deref() {
        Some("sup") if !omit_sup => styled = format!("<sup>{styled}</sup>"),
        Some("sub") => styled = format!("<sub>{styled}</sub>"),
        Some("baseline") => {
            styled = format!(r#"<span style="vertical-align:baseline">{styled}</span>"#)
        }
        _ => {}
    }

    let mut out = String::new();
    if let Some(ref pfx) = fmt.prefix {
        out.push_str(pfx);
    }
    append_clean_affix(&mut out, &styled);
    if let Some(ref sfx) = fmt.suffix {
        append_clean_affix(&mut out, sfx);
    }
    out
}

// ---------------------------------------------------------------------------
// Evaluator Context & AST Execution
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ItemDerivedMeta<'a> {
    item: &'a Value,
    citation_number: usize,
    year_suffix: String,
    et_al_use_first_override: Option<usize>,
    disambiguate_flag: bool,
}

impl<'a> ItemDerivedMeta<'a> {
    fn new(item: &'a Value, citation_number: usize) -> Self {
        Self {
            item,
            citation_number,
            year_suffix: String::new(),
            et_al_use_first_override: None,
            disambiguate_flag: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct EvalOutcome {
    text: String,
    vars_called: bool,
    non_empty_var: bool,
}

struct EvalContext<'a> {
    style: &'a CompiledCslStyle,
    locale: &'a ResolvedLocale,
    item: &'a Value,
    meta: &'a ItemDerivedMeta<'a>,
    is_citation: bool,
    is_subsequent: bool,
    position: &'a str,
    is_sort_key: bool,
    sort_key: Option<&'a CslSortKey>,
    suppress_author_active: bool,
    substituted_vars: HashSet<String>,
    macro_stack: Vec<String>,
    warnings: &'a mut Vec<String>,
    bib_subsequent_author_sub: Option<&'a str>,
    bib_prev_author_key: Option<&'a str>,
    bib_author_check_active: bool,
    bib_captured_author_key: Option<String>,
}

impl<'a> EvalContext<'a> {
    fn variable_raw(&self, var: &str) -> Option<String> {
        if self.substituted_vars.contains(var) {
            return None;
        }
        match var {
            "citation-number" => {
                if self.meta.citation_number > 0 {
                    Some(self.meta.citation_number.to_string())
                } else {
                    None
                }
            }
            "year-suffix" => {
                if !self.meta.year_suffix.is_empty() {
                    Some(self.meta.year_suffix.clone())
                } else {
                    None
                }
            }
            "locator" => self.item.get("locator").and_then(|v| match v {
                Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            }),
            _ => {
                let data = self.item.get("itemData").unwrap_or(self.item);
                if let Some(val) = data.get(var) {
                    match val {
                        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    }
                } else if var == "page-first" {
                    data.get("page").and_then(|v| v.as_str()).and_then(|p| {
                        let first = p
                            .split(['-', '\u{2013}', ','])
                            .next()
                            .map(str::trim)
                            .unwrap_or("");
                        if first.is_empty() {
                            None
                        } else {
                            Some(first.to_string())
                        }
                    })
                } else if var == "citation-label" {
                    data.get("citation-key")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                } else {
                    None
                }
            }
        }
    }

    fn variable_is_present(&self, var: &str) -> bool {
        if self.substituted_vars.contains(var) {
            return false;
        }
        if matches!(
            var,
            "author"
                | "editor"
                | "translator"
                | "container-author"
                | "collection-editor"
                | "editorial-director"
                | "recipient"
                | "reviewed-author"
                | "original-author"
                | "director"
                | "composer"
                | "interviewer"
                | "illustrator"
        ) {
            if self.suppress_author_active && var == "author" {
                return false;
            }
            return !parse_persons_from_item(self.item, var).is_empty();
        }
        if is_csl_date_variable(var) {
            return !parse_csl_date(self.item, var).is_empty();
        }
        self.variable_raw(var).is_some()
    }

    fn eval_node_list(&mut self, nodes: &[CslNode], delimiter: Option<&str>) -> EvalOutcome {
        let mut pieces: Vec<String> = Vec::new();
        let mut vars_called = false;
        let mut non_empty_var = false;

        for node in nodes {
            let out = self.eval_node(node);
            if out.vars_called {
                vars_called = true;
            }
            if out.non_empty_var {
                non_empty_var = true;
            }
            if !out.text.is_empty() {
                pieces.push(out.text);
            }
        }

        let mut text = String::new();
        if let Some(delim) = delimiter {
            for (idx, piece) in pieces.iter().enumerate() {
                if idx > 0 {
                    append_clean_affix(&mut text, delim);
                }
                append_clean_affix(&mut text, piece);
            }
        } else {
            for piece in &pieces {
                append_clean_affix(&mut text, piece);
            }
        }

        EvalOutcome {
            text,
            vars_called,
            non_empty_var,
        }
    }

    fn eval_node(&mut self, node: &CslNode) -> EvalOutcome {
        match node {
            CslNode::Text(t) => self.eval_text(t),
            CslNode::Group(g) => {
                let inner = self.eval_node_list(&g.children, g.formatting.delimiter.as_deref());
                // Exact CSL 1.0.2 group suppression rule:
                // If any variable was called inside the group (directly or via macro)
                // and NONE of the called variables rendered non-empty output, suppress the group!
                if inner.vars_called && !inner.non_empty_var {
                    return EvalOutcome {
                        text: String::new(),
                        vars_called: true,
                        non_empty_var: false,
                    };
                }
                let formatted =
                    apply_formatting_inner(&inner.text, &g.formatting, self.locale, false);
                EvalOutcome {
                    text: formatted,
                    vars_called: inner.vars_called,
                    non_empty_var: inner.non_empty_var,
                }
            }
            CslNode::Names(n) => self.eval_names(n),
            CslNode::Date(d) => self.eval_date(d),
            CslNode::Number(n) => self.eval_number(n),
            CslNode::Label(l) => self.eval_label(l, None),
            CslNode::Choose(branches) => {
                for br in branches {
                    let matched = match br.condition {
                        Some(ref cond) => self.eval_condition(cond),
                        None => true,
                    };
                    if matched {
                        return self.eval_node_list(&br.children, None);
                    }
                }
                EvalOutcome::default()
            }
        }
    }

    fn eval_text(&mut self, t: &CslText) -> EvalOutcome {
        match &t.source {
            CslTextSource::Macro(name) => {
                if self.macro_stack.len() >= MAX_MACRO_DEPTH {
                    self.warnings.push(format!(
                        "CSL macro recursion depth exceeded {MAX_MACRO_DEPTH} at '{name}'"
                    ));
                    return EvalOutcome::default();
                }
                if self.macro_stack.iter().any(|m| m == name) {
                    self.warnings
                        .push(format!("cyclic CSL macro reference skipped: '{name}'"));
                    return EvalOutcome::default();
                }
                let Some(body) = self.style.macros.get(name) else {
                    self.warnings
                        .push(format!("undefined CSL macro '{name}' referenced"));
                    return EvalOutcome::default();
                };
                self.macro_stack.push(name.clone());
                let inner = self.eval_node_list(body, None);
                self.macro_stack.pop();

                let mut val = inner.text;
                if !val.is_empty() {
                    if t.strip_periods {
                        val = val.replace('.', "");
                    }
                    if let Some(tc) = t.text_case {
                        val = apply_text_case(&val, tc);
                    }
                    if t.quotes {
                        let oq = lookup_term(self.locale, "open-quote", "long", false)
                            .unwrap_or("\u{201C}");
                        let cq = lookup_term(self.locale, "close-quote", "long", false)
                            .unwrap_or("\u{201D}");
                        val = format!("{oq}{val}{cq}");
                    }
                }
                let formatted = apply_formatting_inner(&val, &t.formatting, self.locale, false);
                EvalOutcome {
                    text: formatted,
                    vars_called: inner.vars_called,
                    non_empty_var: inner.non_empty_var,
                }
            }
            CslTextSource::Variable(var) => {
                let data = self.item.get("itemData").unwrap_or(self.item);
                let mut raw = if t.form.as_deref() == Some("short") {
                    match var.as_str() {
                        "container-title" => data
                            .get("container-title-short")
                            .or_else(|| data.get("journalAbbreviation"))
                            .and_then(|v| v.as_str())
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .or_else(|| self.variable_raw(var)),
                        "title" => data
                            .get("title-short")
                            .or_else(|| data.get("shortTitle"))
                            .and_then(|v| v.as_str())
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .or_else(|| self.variable_raw(var)),
                        _ => self.variable_raw(var),
                    }
                } else {
                    self.variable_raw(var)
                };

                if var == "DOI"
                    && let Some(ref s) = raw
                    && t.formatting
                        .prefix
                        .as_deref()
                        .is_some_and(|p| p.contains("doi.org/"))
                {
                    let stripped = s
                        .trim_start_matches("https://doi.org/")
                        .trim_start_matches("http://doi.org/");
                    raw = Some(stripped.to_string());
                }

                if var == "page"
                    && let Some(ref s) = raw
                {
                    let pdelim = lookup_term(self.locale, "page-range-delimiter", "long", false)
                        .unwrap_or("\u{2013}");
                    raw = Some(format_page_range(s, self.style.page_range_format, pdelim));
                }

                let Some(mut val) = raw else {
                    return EvalOutcome {
                        text: String::new(),
                        vars_called: true,
                        non_empty_var: false,
                    };
                };

                if t.strip_periods {
                    val = val.replace('.', "");
                }
                if let Some(tc) = t.text_case {
                    val = apply_text_case(&val, tc);
                }
                if t.quotes {
                    let oq =
                        lookup_term(self.locale, "open-quote", "long", false).unwrap_or("\u{201C}");
                    let cq = lookup_term(self.locale, "close-quote", "long", false)
                        .unwrap_or("\u{201D}");
                    val = format!("{oq}{val}{cq}");
                }
                let formatted = apply_formatting_inner(&val, &t.formatting, self.locale, false);
                EvalOutcome {
                    text: formatted,
                    vars_called: true,
                    non_empty_var: !val.is_empty(),
                }
            }
            CslTextSource::Term(term_name) => {
                let form = t.form.as_deref().unwrap_or("long");
                let plural = t.plural.unwrap_or(false);
                let mut val = lookup_term(self.locale, term_name, form, plural)
                    .unwrap_or("")
                    .to_string();
                if val.is_empty() {
                    return EvalOutcome::default();
                }
                if t.strip_periods {
                    val = val.replace('.', "");
                }
                if let Some(tc) = t.text_case {
                    val = apply_text_case(&val, tc);
                }
                let formatted = apply_formatting_inner(&val, &t.formatting, self.locale, false);
                EvalOutcome {
                    text: formatted,
                    vars_called: false,
                    non_empty_var: false,
                }
            }
            CslTextSource::Value(lit) => {
                let mut val = lit.clone();
                if t.strip_periods {
                    val = val.replace('.', "");
                }
                if let Some(tc) = t.text_case {
                    val = apply_text_case(&val, tc);
                }
                let formatted = apply_formatting_inner(&val, &t.formatting, self.locale, false);
                EvalOutcome {
                    text: formatted,
                    vars_called: false,
                    non_empty_var: false,
                }
            }
        }
    }

    fn eval_names(&mut self, n: &CslNames) -> EvalOutcome {
        let base_inh = if self.is_citation {
            self.style
                .citation
                .inheritable
                .merged_over(&self.style.inheritable)
        } else if let Some(ref bib) = self.style.bibliography {
            bib.inheritable.merged_over(&self.style.inheritable)
        } else {
            self.style.inheritable.clone()
        };

        let mut name_cfg = n
            .children
            .iter()
            .find_map(|c| match c {
                CslNamesChild::Name(nc) => Some((**nc).clone()),
                _ => None,
            })
            .unwrap_or_default();
        if let Some(sk) = self.sort_key {
            if let Some(min_n) = sk.names_min {
                name_cfg.inheritable.et_al_min = Some(min_n);
            }
            if let Some(first_n) = sk.names_use_first {
                name_cfg.inheritable.et_al_use_first = Some(first_n);
            }
            if let Some(use_last) = sk.names_use_last {
                name_cfg.inheritable.et_al_use_last = Some(use_last);
            }
        }
        let et_al_cfg = n.children.iter().find_map(|c| match c {
            CslNamesChild::EtAl(ea) => Some(ea),
            _ => None,
        });

        let mut rendered_vars: Vec<(String, String, String)> = Vec::new();
        for var in &n.variables {
            if self.substituted_vars.contains(var) {
                continue;
            }
            if self.suppress_author_active && var == "author" {
                continue;
            }
            let persons = parse_persons_from_item(self.item, var);
            if persons.is_empty() {
                continue;
            }
            let (names_str, count) = format_name_list(
                &persons,
                &name_cfg,
                et_al_cfg,
                &base_inh,
                self.style.demote_non_dropping_particle,
                self.style.initialize_with_hyphen,
                self.locale,
                self.is_subsequent,
                if self.is_sort_key {
                    None
                } else {
                    self.meta.et_al_use_first_override
                },
                self.is_sort_key,
            );
            if names_str.is_empty() {
                continue;
            }
            // Assemble <name> and <label> in child declaration order.
            let has_name_child = n
                .children
                .iter()
                .any(|c| matches!(c, CslNamesChild::Name(_)));
            let mut before_name = String::new();
            let mut after_name = String::new();
            if has_name_child {
                let mut seen_name = false;
                for ch in &n.children {
                    match ch {
                        CslNamesChild::Name(_) => seen_name = true,
                        CslNamesChild::Label(lbl) => {
                            let mut lbl_eff = lbl.clone();
                            lbl_eff.variable = Some(var.clone());
                            let l_out = self.eval_label(&lbl_eff, Some(count > 1));
                            if seen_name {
                                after_name.push_str(&l_out.text);
                            } else {
                                before_name.push_str(&l_out.text);
                            }
                        }
                        CslNamesChild::EtAl(_) => {}
                    }
                }
            } else {
                for ch in &n.children {
                    if let CslNamesChild::Label(lbl) = ch {
                        let mut lbl_eff = lbl.clone();
                        lbl_eff.variable = Some(var.clone());
                        let l_out = self.eval_label(&lbl_eff, Some(count > 1));
                        after_name.push_str(&l_out.text);
                    }
                }
            }
            rendered_vars.push((before_name, names_str, after_name));
        }

        if rendered_vars.is_empty()
            && !(self.suppress_author_active && n.variables.iter().any(|v| v == "author"))
        {
            // Try <substitute> in order, inheriting parent <names> <name>/<et-al>/<label> when child <names> omits them.
            for sub in &n.substitute {
                let mut sub_out = match sub {
                    CslNode::Names(sub_names) => {
                        let mut inherited = sub_names.clone();
                        if inherited.children.is_empty() {
                            inherited.children = n.children.clone();
                        }
                        self.eval_names(&inherited)
                    }
                    other => self.eval_node(other),
                };
                if !sub_out.text.is_empty() {
                    if self.bib_author_check_active {
                        self.bib_author_check_active = false;
                    }
                    // Mark substituted variable consumed for subsequent nodes in the same item.
                    match sub {
                        CslNode::Names(sn) => {
                            for v in &sn.variables {
                                self.substituted_vars.insert(v.clone());
                            }
                        }
                        CslNode::Text(st) => {
                            if let CslTextSource::Variable(ref v) = st.source {
                                self.substituted_vars.insert(v.clone());
                            }
                        }
                        _ => {}
                    }
                    sub_out.text =
                        apply_formatting_inner(&sub_out.text, &n.formatting, self.locale, false);
                    sub_out.vars_called = true;
                    sub_out.non_empty_var = true;
                    return sub_out;
                }
            }
        }

        if rendered_vars.is_empty() {
            return EvalOutcome {
                text: String::new(),
                vars_called: true,
                non_empty_var: false,
            };
        }

        let delim = n
            .formatting
            .delimiter
            .as_deref()
            .or(base_inh.names_delimiter.as_deref())
            .unwrap_or("; ");
        let is_count_form = name_cfg
            .inheritable
            .name_form
            .as_deref()
            .or(base_inh.name_form.as_deref())
            == Some("count");
        if self.bib_author_check_active && !self.is_sort_key && !is_count_form {
            let names_key = rendered_vars
                .iter()
                .map(|(_, names_str, _)| names_str.as_str())
                .collect::<Vec<_>>()
                .join(delim);
            self.bib_captured_author_key = Some(names_key.clone());
            self.bib_author_check_active = false;
            if let (Some(sub_str), Some(prev)) =
                (self.bib_subsequent_author_sub, self.bib_prev_author_key)
                && prev == names_key
                && !names_key.is_empty()
            {
                if rendered_vars.len() == 1 {
                    rendered_vars[0].1 = sub_str.to_string();
                } else {
                    let formatted =
                        apply_formatting_inner(sub_str, &n.formatting, self.locale, false);
                    return EvalOutcome {
                        text: formatted,
                        vars_called: true,
                        non_empty_var: true,
                    };
                }
            }
        }
        let joined = rendered_vars
            .into_iter()
            .map(|(before, names, after)| format!("{before}{names}{after}"))
            .collect::<Vec<_>>()
            .join(delim);
        let formatted = apply_formatting_inner(&joined, &n.formatting, self.locale, false);
        EvalOutcome {
            text: formatted,
            vars_called: true,
            non_empty_var: true,
        }
    }

    fn eval_date(&mut self, d: &CslDate) -> EvalOutcome {
        if self.substituted_vars.contains(&d.variable) {
            return EvalOutcome {
                text: String::new(),
                vars_called: true,
                non_empty_var: false,
            };
        }
        let parsed = parse_csl_date(self.item, &d.variable);
        if parsed.is_empty() {
            return EvalOutcome {
                text: String::new(),
                vars_called: true,
                non_empty_var: false,
            };
        }
        let implicit_ys = if d.variable == "issued"
            && !self.meta.year_suffix.is_empty()
            && !style_explicitly_uses_year_suffix(self.style)
        {
            Some(self.meta.year_suffix.as_str())
        } else {
            None
        };
        let rendered = render_csl_date(d, &parsed, self.locale, implicit_ys);
        EvalOutcome {
            non_empty_var: !rendered.is_empty(),
            text: rendered,
            vars_called: true,
        }
    }

    fn eval_number(&mut self, n: &CslNumber) -> EvalOutcome {
        let Some(raw) = self.variable_raw(&n.variable) else {
            return EvalOutcome {
                text: String::new(),
                vars_called: true,
                non_empty_var: false,
            };
        };
        let formatted_num = match n.form.as_str() {
            "ordinal" => {
                if let Ok(num) = raw.trim().parse::<i32>() {
                    format_ordinal(num, self.locale, false)
                } else {
                    raw
                }
            }
            "long-ordinal" => {
                if let Ok(num) = raw.trim().parse::<i32>() {
                    format_ordinal(num, self.locale, true)
                } else {
                    raw
                }
            }
            "roman" => {
                if let Ok(num) = raw.trim().parse::<u32>() {
                    format_roman(num)
                } else {
                    raw
                }
            }
            _ => {
                if n.variable == "page" {
                    let pdelim = lookup_term(self.locale, "page-range-delimiter", "long", false)
                        .unwrap_or("\u{2013}");
                    format_page_range(&raw, self.style.page_range_format, pdelim)
                } else {
                    raw
                }
            }
        };
        let out = if let Some(tc) = n.text_case {
            apply_text_case(&formatted_num, tc)
        } else {
            formatted_num
        };
        let wrapped = apply_formatting_inner(&out, &n.formatting, self.locale, false);
        EvalOutcome {
            text: wrapped,
            vars_called: true,
            non_empty_var: !out.is_empty(),
        }
    }

    fn eval_label(&self, l: &CslLabel, plural_override: Option<bool>) -> EvalOutcome {
        let var = l.variable.as_deref().unwrap_or("page");
        let term_name = if var == "locator" {
            self.item
                .get("label")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("page")
        } else {
            var
        };

        let raw_val = if var == "locator" || !matches!(var, "author" | "editor" | "translator") {
            self.variable_raw(var)
        } else {
            None
        };
        if plural_override.is_none() && raw_val.is_none() {
            return EvalOutcome::default();
        }

        let is_plural = match l.plural.as_deref() {
            Some("always") => true,
            Some("never") => false,
            _ => {
                if let Some(po) = plural_override {
                    po
                } else {
                    raw_val.as_deref().is_some_and(|v| {
                        v.contains('-')
                            || v.contains('\u{2013}')
                            || v.contains(',')
                            || v.contains('&')
                    })
                }
            }
        };

        let form = l.form.as_deref().unwrap_or("long");
        let Some(term_val) = lookup_term(self.locale, term_name, form, is_plural) else {
            return EvalOutcome::default();
        };
        let mut text = term_val.to_string();
        if l.strip_periods {
            text = text.replace('.', "");
        }
        if let Some(tc) = l.text_case {
            text = apply_text_case(&text, tc);
        }
        let formatted = apply_formatting_inner(&text, &l.formatting, self.locale, false);
        EvalOutcome {
            text: formatted,
            vars_called: false,
            non_empty_var: false,
        }
    }

    fn eval_condition(&self, cond: &CslCondition) -> bool {
        let mut results: Vec<bool> = Vec::new();
        let data = self.item.get("itemData").unwrap_or(self.item);
        let item_type = data.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let loc_label = self
            .item
            .get("label")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("page");
        let has_locator = self.variable_raw("locator").is_some();

        for ty in &cond.types {
            results.push(item_type.eq_ignore_ascii_case(ty));
        }
        for var in &cond.variables {
            results.push(self.variable_is_present(var));
        }
        for var in &cond.is_numeric {
            let is_num = self.variable_raw(var).is_some_and(|v| is_csl_numeric(&v));
            results.push(is_num);
        }
        for var in &cond.is_uncertain_date {
            let uncertain = parse_csl_date(self.item, var).circa;
            results.push(uncertain);
        }
        for pos in &cond.positions {
            let m = match pos.as_str() {
                "ibid-with-locator" => self.position == "ibid-with-locator",
                "ibid" => self.position == "ibid" || self.position == "ibid-with-locator",
                "subsequent" => self.position != "first",
                "near-note" => self.position == "near-note",
                _ => self.position == "first",
            };
            results.push(m);
        }
        for loc in &cond.locators {
            results.push(has_locator && loc_label.eq_ignore_ascii_case(loc));
        }
        if let Some(d) = cond.disambiguate {
            results.push(d == self.meta.disambiguate_flag);
        }

        if results.is_empty() {
            return false;
        }
        match cond.match_mode {
            MatchMode::All => results.into_iter().all(|b| b),
            MatchMode::Any => results.into_iter().any(|b| b),
            MatchMode::None => !results.into_iter().any(|b| b),
        }
    }
}

fn is_csl_numeric(val: &str) -> bool {
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return false;
    }
    let has_digit = trimmed.chars().any(|c| c.is_ascii_digit());
    if !has_digit {
        return false;
    }
    // Check that tokens are numeric or range/ordinal numbers rather than prose.
    trimmed
        .split(|c: char| matches!(c, ',' | ';' | '&' | '-' | '\u{2013}' | ' '))
        .filter(|tok| !tok.is_empty())
        .all(|tok| tok.chars().any(|c| c.is_ascii_digit()) && tok.len() <= 16)
}

fn nodes_use_year_suffix(nodes: &[CslNode]) -> bool {
    nodes.iter().any(|n| match n {
        CslNode::Text(t) => matches!(&t.source, CslTextSource::Variable(v) if v == "year-suffix"),
        CslNode::Group(g) => nodes_use_year_suffix(&g.children),
        CslNode::Choose(branches) => branches.iter().any(|b| nodes_use_year_suffix(&b.children)),
        CslNode::Names(ns) => nodes_use_year_suffix(&ns.substitute),
        _ => false,
    })
}

fn style_explicitly_uses_year_suffix(style: &CompiledCslStyle) -> bool {
    style
        .citation
        .layouts
        .iter()
        .any(|l| nodes_use_year_suffix(&l.nodes))
        || style
            .bibliography
            .as_ref()
            .is_some_and(|b| b.layouts.iter().any(|l| nodes_use_year_suffix(&l.nodes)))
        || style.macros.values().any(|m| nodes_use_year_suffix(m))
}

fn find_first_names_node<'a>(
    nodes: &'a [CslNode],
    macros: &'a HashMap<String, Vec<CslNode>>,
    depth: usize,
) -> Option<&'a CslNames> {
    if depth >= MAX_MACRO_DEPTH {
        return None;
    }
    for n in nodes {
        match n {
            CslNode::Names(ns) => return Some(ns),
            CslNode::Group(g) => {
                if let Some(found) = find_first_names_node(&g.children, macros, depth + 1) {
                    return Some(found);
                }
            }
            CslNode::Text(t) => {
                if let CslTextSource::Macro(ref name) = t.source
                    && let Some(body) = macros.get(name)
                    && let Some(found) = find_first_names_node(body, macros, depth + 1)
                {
                    return Some(found);
                }
            }
            CslNode::Choose(branches) => {
                for br in branches {
                    if let Some(found) = find_first_names_node(&br.children, macros, depth + 1) {
                        return Some(found);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn select_layout<'a>(layouts: &'a [CslLayout], item: &Value) -> Option<&'a CslLayout> {
    if layouts.is_empty() {
        return None;
    }
    let data = item.get("itemData").unwrap_or(item);
    let item_lang = data
        .get("language")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let inferred_lang = item_lang.or_else(|| {
        if layouts.iter().any(|l| l.locale.is_some()) {
            let title = data.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let has_cjk = contains_cjk(title)
                || parse_persons_from_item(item, "author")
                    .iter()
                    .any(|p| p.is_cjk);
            Some(if has_cjk { "zh" } else { "en" })
        } else {
            None
        }
    });

    if let Some(lang) = inferred_lang {
        let low = lang.to_ascii_lowercase();
        let prefix = low.split('-').next().unwrap_or("");
        if let Some(exact) = layouts.iter().find(|l| {
            l.locale.as_deref().is_some_and(|ll| {
                ll.split_whitespace()
                    .any(|tok| tok.eq_ignore_ascii_case(&low))
            })
        }) {
            return Some(exact);
        }
        if let Some(pref) = layouts.iter().find(|l| {
            l.locale.as_deref().is_some_and(|ll| {
                ll.split_whitespace()
                    .any(|tok| tok.eq_ignore_ascii_case(prefix))
            })
        }) {
            return Some(pref);
        }
    }
    layouts
        .iter()
        .find(|l| l.locale.is_none())
        .or_else(|| layouts.first())
}

fn layout_locale<'a>(
    style: &'a CompiledCslStyle,
    item: &Value,
    default_lang: &str,
    default_loc: &'a ResolvedLocale,
    cache: &'a mut HashMap<String, ResolvedLocale>,
) -> &'a ResolvedLocale {
    if let Some(layout) = select_layout(&style.citation.layouts, item)
        && let Some(ref ll) = layout.locale
    {
        let first_tag = ll.split_whitespace().next().unwrap_or(default_lang);
        if !first_tag.eq_ignore_ascii_case(default_lang) {
            return cache
                .entry(first_tag.to_string())
                .or_insert_with(|| resolve_locale(style, first_tag));
        }
    }
    default_loc
}

#[derive(Debug, Clone)]
enum PrecomputedSortKeyValue {
    CitationNumber(usize),
    Date(ParsedCslDate),
    Text(String),
}

struct PrecomputedSortTuple {
    values: Vec<PrecomputedSortKeyValue>,
    citation_number: usize,
}

#[cfg(test)]
thread_local! {
    static SORT_KEY_EVAL_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn eval_sort_key_value(
    style: &CompiledCslStyle,
    locale: &ResolvedLocale,
    item: &Value,
    meta: &ItemDerivedMeta<'_>,
    key: &CslSortKey,
    warnings: &mut Vec<String>,
) -> PrecomputedSortKeyValue {
    #[cfg(test)]
    SORT_KEY_EVAL_COUNT.with(|c| c.set(c.get() + 1));

    if key.variable.as_deref() == Some("citation-number") {
        return PrecomputedSortKeyValue::CitationNumber(meta.citation_number);
    }
    if let Some(var) = key.variable.as_deref()
        && is_csl_date_variable(var)
    {
        return PrecomputedSortKeyValue::Date(parse_csl_date(item, var));
    }
    let mut ctx = EvalContext {
        style,
        locale,
        item,
        meta,
        is_citation: false,
        is_subsequent: false,
        position: "first",
        is_sort_key: true,
        sort_key: Some(key),
        suppress_author_active: false,
        substituted_vars: HashSet::new(),
        macro_stack: Vec::new(),
        warnings,
        bib_subsequent_author_sub: None,
        bib_prev_author_key: None,
        bib_author_check_active: false,
        bib_captured_author_key: None,
    };
    let raw = if let Some(ref var) = key.variable {
        if matches!(var.as_str(), "author" | "editor" | "translator") {
            let mut nm = CslName::default();
            nm.inheritable.name_as_sort_order = Some("all".to_string());
            nm.inheritable.et_al_min = key.names_min;
            nm.inheritable.et_al_use_first = key.names_use_first;
            nm.inheritable.et_al_use_last = key.names_use_last;
            let n = CslNames {
                variables: vec![var.clone()],
                children: vec![CslNamesChild::Name(Box::new(nm))],
                ..Default::default()
            };
            ctx.eval_names(&n).text
        } else {
            ctx.variable_raw(var).unwrap_or_default()
        }
    } else if let Some(ref mac) = key.macro_name {
        let t = CslText {
            source: CslTextSource::Macro(mac.clone()),
            form: None,
            plural: None,
            strip_periods: false,
            quotes: false,
            text_case: None,
            formatting: CslFormatting::default(),
        };
        ctx.eval_text(&t).text
    } else {
        String::new()
    };
    PrecomputedSortKeyValue::Text(strip_csl_inline_html(&raw).trim().to_lowercase())
}

fn precompute_sort_keys(
    style: &CompiledCslStyle,
    locale: &ResolvedLocale,
    item: &Value,
    meta: &ItemDerivedMeta<'_>,
    keys: &[CslSortKey],
    warnings: &mut Vec<String>,
) -> PrecomputedSortTuple {
    let values = keys
        .iter()
        .map(|k| eval_sort_key_value(style, locale, item, meta, k, warnings))
        .collect();
    PrecomputedSortTuple {
        values,
        citation_number: meta.citation_number,
    }
}

fn compare_precomputed_sort_keys(
    a: &PrecomputedSortTuple,
    b: &PrecomputedSortTuple,
    keys: &[CslSortKey],
) -> std::cmp::Ordering {
    for ((va, vb), k) in a.values.iter().zip(&b.values).zip(keys) {
        let ord = match (va, vb) {
            (
                PrecomputedSortKeyValue::CitationNumber(na),
                PrecomputedSortKeyValue::CitationNumber(nb),
            ) => {
                if k.descending {
                    nb.cmp(na)
                } else {
                    na.cmp(nb)
                }
            }
            (PrecomputedSortKeyValue::Date(da), PrecomputedSortKeyValue::Date(db)) => {
                compare_csl_dates_for_sort(da, db, k.descending)
            }
            (PrecomputedSortKeyValue::Text(sa), PrecomputedSortKeyValue::Text(sb)) => {
                match (sa.is_empty(), sb.is_empty()) {
                    (true, true) => std::cmp::Ordering::Equal,
                    (true, false) => std::cmp::Ordering::Greater,
                    (false, true) => std::cmp::Ordering::Less,
                    (false, false) => {
                        if k.descending {
                            sb.cmp(sa)
                        } else {
                            sa.cmp(sb)
                        }
                    }
                }
            }
            _ => std::cmp::Ordering::Equal,
        };
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    a.citation_number.cmp(&b.citation_number)
}

// ---------------------------------------------------------------------------
// Document Rendering Pipeline
// ---------------------------------------------------------------------------

impl CompiledCslStyle {
    /// Evaluates all citations and bibliography entries for a document according to CSL 1.0.2.
    pub fn render_document(
        &self,
        citations: &[CslCitationInput],
        canonical_key_fn: impl Fn(&Value) -> String,
    ) -> CslRenderedDocument {
        let mut warnings = self.parse_warnings.clone();
        let default_lang = self.effective_locale(None);
        let default_loc = resolve_locale(self, &default_lang);
        let mut locale_cache: HashMap<String, ResolvedLocale> = HashMap::new();

        // 1. Collect unique references in first-cited appearance order.
        let mut key_to_idx: HashMap<String, usize> = HashMap::new();
        let mut unique_metas: Vec<ItemDerivedMeta<'_>> = Vec::new();
        for cit in citations {
            for item in &cit.items {
                let key = canonical_key_fn(item);
                if let std::collections::hash_map::Entry::Vacant(e) = key_to_idx.entry(key) {
                    let num = unique_metas.len() + 1;
                    e.insert(num - 1);
                    unique_metas.push(ItemDerivedMeta::new(item, num));
                }
            }
        }

        // 2. If <bibliography> has <sort>, sort unique_metas first and re-assign citation-number.
        let mut bib_order: Vec<usize> = (0..unique_metas.len()).collect();
        if let Some(ref bib) = self.bibliography
            && !bib.sort_keys.is_empty()
            && unique_metas.len() > 1
        {
            let bib_sort_keys: Vec<PrecomputedSortTuple> = unique_metas
                .iter()
                .map(|meta| {
                    precompute_sort_keys(
                        self,
                        &default_loc,
                        meta.item,
                        meta,
                        &bib.sort_keys,
                        &mut warnings,
                    )
                })
                .collect();
            bib_order.sort_by(|&ia, &ib| {
                compare_precomputed_sort_keys(
                    &bib_sort_keys[ia],
                    &bib_sort_keys[ib],
                    &bib.sort_keys,
                )
            });
            for (pos, &idx) in bib_order.iter().enumerate() {
                unique_metas[idx].citation_number = pos + 1;
            }
        }

        // 3. Disambiguation (disambiguate-add-names + disambiguate-add-year-suffix).
        self.compute_disambiguation(&mut unique_metas, &bib_order, &default_loc, &mut warnings);

        // 4. Render each citation cluster in document order.
        let mut seen_keys: HashSet<String> = HashSet::new();
        let mut prev_single_key: Option<String> = None;
        let mut prev_had_locator = false;
        let mut rendered_citations = Vec::with_capacity(citations.len());

        let cit_layout_outer_sup = self
            .citation
            .layouts
            .first()
            .and_then(|l| l.formatting.vertical_align.as_deref())
            == Some("sup");

        for cit in citations {
            // Prepare item metas in citation order (and sort via <citation><sort> if defined).
            let mut cit_items: Vec<(&Value, usize, String)> = cit
                .items
                .iter()
                .filter_map(|item| {
                    let key = canonical_key_fn(item);
                    let meta_idx = *key_to_idx.get(&key)?;
                    Some((item, meta_idx, key))
                })
                .collect();

            if !self.citation.sort_keys.is_empty() && cit_items.len() > 1 {
                let mut keyed_items: Vec<(PrecomputedSortTuple, (&Value, usize, String))> =
                    cit_items
                        .into_iter()
                        .map(|entry| {
                            let sort_key = precompute_sort_keys(
                                self,
                                &default_loc,
                                entry.0,
                                &unique_metas[entry.1],
                                &self.citation.sort_keys,
                                &mut warnings,
                            );
                            (sort_key, entry)
                        })
                        .collect();
                keyed_items.sort_by(|(ka, _), (kb, _)| {
                    compare_precomputed_sort_keys(ka, kb, &self.citation.sort_keys)
                });
                cit_items = keyed_items.into_iter().map(|(_, entry)| entry).collect();
            }

            let mut rendered_entries: Vec<RenderedCitEntry> = Vec::with_capacity(cit_items.len());
            for &(item, meta_idx, ref key) in &cit_items {
                let is_ibid =
                    cit_items.len() == 1 && prev_single_key.as_deref() == Some(key.as_str());
                let has_loc = item
                    .get("locator")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty());
                let is_subsequent = seen_keys.contains(key);
                let position = if is_ibid {
                    if has_loc || prev_had_locator {
                        "ibid-with-locator"
                    } else {
                        "ibid"
                    }
                } else if is_subsequent {
                    "subsequent"
                } else {
                    "first"
                };

                let item_meta = &unique_metas[meta_idx];

                let suppress_author = item
                    .get("suppress-author")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let layout = select_layout(&self.citation.layouts, item);
                let item_loc =
                    layout_locale(self, item, &default_lang, &default_loc, &mut locale_cache);

                let body_html = if let Some(lay) = layout {
                    let mut ctx = EvalContext {
                        style: self,
                        locale: item_loc,
                        item,
                        meta: item_meta,
                        is_citation: true,
                        is_subsequent,
                        position,
                        is_sort_key: false,
                        sort_key: None,
                        suppress_author_active: suppress_author,
                        substituted_vars: HashSet::new(),
                        macro_stack: Vec::new(),
                        warnings: &mut warnings,
                        bib_subsequent_author_sub: None,
                        bib_prev_author_key: None,
                        bib_author_check_active: false,
                        bib_captured_author_key: None,
                    };
                    ctx.eval_node_list(&lay.nodes, None).text
                } else {
                    String::new()
                };

                // Compute author-only and year-only strings for year collapse if needed.
                let author_group_key = if !suppress_author
                    && item
                        .get("prefix")
                        .and_then(|v| v.as_str())
                        .is_none_or(|s| s.trim().is_empty())
                    && matches!(
                        self.citation.collapse,
                        Some(
                            CollapseMode::Year
                                | CollapseMode::YearSuffix
                                | CollapseMode::YearSuffixRanged
                        )
                    ) {
                    self.extract_primary_author_key(item, item_loc, item_meta, &mut warnings)
                } else {
                    None
                };

                let pfx = item
                    .get("prefix")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(ToString::to_string);
                let sfx = item
                    .get("suffix")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(ToString::to_string);

                let mut full_item_html = String::new();
                if let Some(ref p) = pfx {
                    full_item_html.push_str(p.trim_start());
                    if !p.ends_with(char::is_whitespace) && !body_html.is_empty() {
                        full_item_html.push(' ');
                    }
                }
                full_item_html.push_str(&body_html);
                if let Some(ref s) = sfx {
                    let attach_direct = s.starts_with(|c: char| {
                        c.is_whitespace() || matches!(c, ',' | ';' | '.' | ':' | '!' | '?')
                    });
                    if !attach_direct && !full_item_html.is_empty() {
                        full_item_html.push(' ');
                    }
                    full_item_html.push_str(s.trim_end());
                }

                let pure_cit_num = if pfx.is_none() && sfx.is_none() && !has_loc {
                    let plain = strip_csl_inline_html(&body_html);
                    let trimmed = plain.trim();
                    let inner_num = trimmed
                        .strip_prefix('[')
                        .and_then(|s| s.strip_suffix(']'))
                        .unwrap_or(trimmed);
                    if inner_num.parse::<usize>().ok() == Some(item_meta.citation_number) {
                        Some((
                            item_meta.citation_number,
                            trimmed.starts_with('[') && trimmed.ends_with(']'),
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                };

                rendered_entries.push(RenderedCitEntry {
                    html: full_item_html,
                    pure_cit_num,
                    author_group_key,
                    has_locator_or_suffix: has_loc || sfx.is_some(),
                });

                seen_keys.insert(key.clone());
            }

            if cit_items.len() == 1 {
                prev_single_key = Some(cit_items[0].2.clone());
                prev_had_locator = cit_items[0]
                    .0
                    .get("locator")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty());
            } else {
                prev_single_key = None;
                prev_had_locator = false;
            }

            let outer_layout = self.citation.layouts.first();
            let item_delim = outer_layout
                .and_then(|l| l.formatting.delimiter.as_deref())
                .unwrap_or("; ");
            let joined_inner =
                self.collapse_citation_entries(&rendered_entries, item_delim, &default_loc);

            let final_html = if let Some(lay) = outer_layout {
                apply_formatting_inner(
                    &joined_inner,
                    &lay.formatting,
                    &default_loc,
                    cit_layout_outer_sup,
                )
            } else {
                joined_inner
            };

            rendered_citations.push(CslRenderedCitation {
                html: final_html,
                superscript: cit_layout_outer_sup,
            });
        }

        // 5. Render bibliography entries in `bib_order`.
        let mut bibliography = Vec::new();
        if let Some(ref bib) = self.bibliography
            && !bib.layouts.is_empty()
        {
            let mut prev_author_str: Option<String> = None;
            for &meta_idx in &bib_order {
                let meta = &unique_metas[meta_idx];
                let layout = select_layout(&bib.layouts, meta.item);
                let item_loc = if let Some(lay) = layout
                    && let Some(ref ll) = lay.locale
                {
                    let first_tag = ll.split_whitespace().next().unwrap_or(&default_lang);
                    locale_cache
                        .entry(first_tag.to_string())
                        .or_insert_with(|| resolve_locale(self, first_tag))
                } else {
                    &default_loc
                };

                let Some(lay) = layout else {
                    continue;
                };

                // Render each top-level node so we can handle second-field-align spacing cleanly
                // and subsequent-author-substitute inside the first <names> evaluation.
                let mut ctx = EvalContext {
                    style: self,
                    locale: item_loc,
                    item: meta.item,
                    meta,
                    is_citation: false,
                    is_subsequent: false,
                    position: "first",
                    is_sort_key: false,
                    sort_key: None,
                    suppress_author_active: false,
                    substituted_vars: HashSet::new(),
                    macro_stack: Vec::new(),
                    warnings: &mut warnings,
                    bib_subsequent_author_sub: bib.subsequent_author_substitute.as_deref(),
                    bib_prev_author_key: prev_author_str.as_deref(),
                    bib_author_check_active: bib.subsequent_author_substitute.is_some(),
                    bib_captured_author_key: None,
                };

                let mut node_outputs: Vec<String> = Vec::with_capacity(lay.nodes.len());
                for node in &lay.nodes {
                    let out = ctx.eval_node(node).text;
                    if !out.is_empty() {
                        node_outputs.push(out);
                    }
                }
                if bib.subsequent_author_substitute.is_some() {
                    prev_author_str = ctx.bib_captured_author_key;
                }

                // Assemble bibliography layout nodes; when `second-field-align` is set, ensure
                // a space separates the aligned first field (e.g., `1.`) and the second field.
                let mut body = String::new();
                let delim = lay.formatting.delimiter.as_deref();
                for (i, piece) in node_outputs.iter().enumerate() {
                    if i > 0 {
                        if let Some(d) = delim {
                            append_clean_affix(&mut body, d);
                        } else if i == 1
                            && bib.second_field_align.is_some()
                            && !body.ends_with(char::is_whitespace)
                            && !piece.starts_with(char::is_whitespace)
                        {
                            body.push(' ');
                        }
                    }
                    append_clean_affix(&mut body, piece);
                }

                let entry_html = apply_formatting_inner(&body, &lay.formatting, item_loc, false);
                bibliography.push(entry_html);
            }
        }

        CslRenderedDocument {
            citations: rendered_citations,
            bibliography,
            unique_references: unique_metas.len(),
            warnings,
        }
    }

    fn extract_primary_author_key(
        &self,
        item: &Value,
        locale: &ResolvedLocale,
        meta: &ItemDerivedMeta<'_>,
        warnings: &mut Vec<String>,
    ) -> Option<String> {
        if let Some(layout) = select_layout(&self.citation.layouts, item)
            && let Some(names_node) = find_first_names_node(&layout.nodes, &self.macros, 0)
        {
            let mut ctx = EvalContext {
                style: self,
                locale,
                item,
                meta,
                is_citation: true,
                is_subsequent: false,
                position: "first",
                is_sort_key: false,
                sort_key: None,
                suppress_author_active: false,
                substituted_vars: HashSet::new(),
                macro_stack: Vec::new(),
                warnings,
                bib_subsequent_author_sub: None,
                bib_prev_author_key: None,
                bib_author_check_active: false,
                bib_captured_author_key: None,
            };
            let out = ctx.eval_names(names_node);
            if !out.text.is_empty() {
                return Some(out.text);
            }
        }
        let persons = parse_persons_from_item(item, "author");
        if persons.is_empty() {
            return None;
        }
        let mut nm = CslName::default();
        nm.inheritable.name_form = Some("short".to_string());
        let inh = self.citation.inheritable.merged_over(&self.inheritable);
        let (s, _) = format_name_list(
            &persons,
            &nm,
            None,
            &inh,
            self.demote_non_dropping_particle,
            self.initialize_with_hyphen,
            locale,
            false,
            meta.et_al_use_first_override,
            false,
        );
        Some(s)
    }

    fn citation_name_options_for_item(&self, item: &Value) -> CslInheritableOptions {
        let base_inh = self.citation.inheritable.merged_over(&self.inheritable);
        if let Some(layout) = select_layout(&self.citation.layouts, item)
            && let Some(names_node) = find_first_names_node(&layout.nodes, &self.macros, 0)
            && let Some(name_inh) = names_node.children.iter().find_map(|c| match c {
                CslNamesChild::Name(nc) => Some(&nc.inheritable),
                _ => None,
            })
        {
            return name_inh.merged_over(&base_inh);
        }
        base_inh
    }

    fn compute_disambiguation(
        &self,
        unique_metas: &mut [ItemDerivedMeta<'_>],
        bib_order: &[usize],
        locale: &ResolvedLocale,
        warnings: &mut Vec<String>,
    ) {
        if !self.citation.disambiguate_add_year_suffix && !self.citation.disambiguate_add_names {
            return;
        }
        let mut full_keys: Vec<Vec<String>> = Vec::with_capacity(unique_metas.len());
        let mut name_opts: Vec<CslInheritableOptions> = Vec::with_capacity(unique_metas.len());
        let mut display_groups: HashMap<(String, String), Vec<usize>> = HashMap::new();
        let mut exact_groups: HashMap<(Vec<String>, String), Vec<usize>> = HashMap::new();

        for (idx, meta) in unique_metas.iter().enumerate() {
            let persons = parse_persons_from_item(meta.item, "author");
            let full_k: Vec<String> = if persons.is_empty() {
                let data = meta.item.get("itemData").unwrap_or(meta.item);
                vec![
                    data.get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown")
                        .to_ascii_lowercase(),
                ]
            } else {
                persons
                    .iter()
                    .map(|p| p.short_display().to_ascii_lowercase())
                    .collect()
            };
            let year = parse_csl_date(meta.item, "issued")
                .start
                .first()
                .map(|y| y.to_string())
                .unwrap_or_else(|| "n.d.".to_string());
            let disp_author = self
                .extract_primary_author_key(meta.item, locale, meta, warnings)
                .unwrap_or_else(|| full_k[0].clone());

            display_groups
                .entry((disp_author, year.clone()))
                .or_default()
                .push(idx);
            exact_groups
                .entry((full_k.clone(), year))
                .or_default()
                .push(idx);
            full_keys.push(full_k);
            name_opts.push(self.citation_name_options_for_item(meta.item));
        }

        // Pass 1: disambiguate-add-names when distinct teams collide on abbreviated display label + year.
        if self.citation.disambiguate_add_names {
            for bucket in display_groups.values() {
                if bucket.len() < 2 {
                    continue;
                }
                let first_fk = &full_keys[bucket[0]];
                if !bucket.iter().any(|&i| &full_keys[i] != first_fk) {
                    continue;
                }
                for &idx in bucket {
                    let fk = &full_keys[idx];
                    let et_al_min = name_opts[idx].et_al_min.unwrap_or(usize::MAX);
                    let base_use_first = name_opts[idx].et_al_use_first.unwrap_or(1).max(1);
                    if fk.len() < et_al_min || base_use_first >= fk.len() {
                        continue;
                    }
                    let start_k = (base_use_first + 1).min(fk.len());
                    let mut chosen = fk.len();
                    for k in start_k..=fk.len() {
                        let collides = bucket.iter().any(|&other| {
                            let ofk = &full_keys[other];
                            ofk != fk
                                && ((k < fk.len() && ofk.len() >= k && ofk[..k] == fk[..k])
                                    || (k == fk.len() && ofk == fk))
                        });
                        if !collides {
                            chosen = k;
                            break;
                        }
                    }
                    unique_metas[idx].et_al_use_first_override = Some(chosen);
                    unique_metas[idx].disambiguate_flag = true;
                }
            }
        }

        // Pass 2: disambiguate-add-year-suffix (`2024a`, `2024b`) for identical author teams + year.
        if self.citation.disambiguate_add_year_suffix {
            let bib_rank: HashMap<usize, usize> = bib_order
                .iter()
                .enumerate()
                .map(|(pos, &idx)| (idx, pos))
                .collect();
            for mut indices in exact_groups.into_values() {
                if indices.len() < 2 {
                    continue;
                }
                indices.sort_by_key(|idx| bib_rank.get(idx).copied().unwrap_or(*idx));
                for (pos, idx) in indices.into_iter().enumerate() {
                    let suffix = if pos < 26 {
                        ((b'a' + pos as u8) as char).to_string()
                    } else {
                        format!("a{pos}")
                    };
                    unique_metas[idx].year_suffix = suffix;
                    unique_metas[idx].disambiguate_flag = true;
                }
            }
        }
    }

    fn collapse_citation_entries(
        &self,
        entries: &[RenderedCitEntry],
        item_delim: &str,
        locale: &ResolvedLocale,
    ) -> String {
        if entries.is_empty() {
            return String::new();
        }
        let Some(mode) = self.citation.collapse else {
            let parts: Vec<&str> = entries.iter().map(|e| e.html.as_str()).collect();
            return parts.join(item_delim);
        };

        let group_delim = self
            .citation
            .cite_group_delimiter
            .as_deref()
            .unwrap_or(item_delim);
        let after_delim = self
            .citation
            .after_collapse_delimiter
            .as_deref()
            .unwrap_or(item_delim);
        let range_delim =
            lookup_term(locale, "page-range-delimiter", "long", false).unwrap_or("\u{2013}");

        match mode {
            CollapseMode::CitationNumber => {
                // Group contiguous increasing pure citation-numbers when run length >= 3.
                let mut out_groups: Vec<String> = Vec::new();
                let mut i = 0usize;
                while i < entries.len() {
                    if let Some((start_n, bracketed)) = entries[i].pure_cit_num {
                        let mut j = i;
                        let mut prev_n = start_n;
                        while j + 1 < entries.len()
                            && entries[j + 1].pure_cit_num == Some((prev_n + 1, bracketed))
                        {
                            j += 1;
                            prev_n += 1;
                        }
                        let span_len = j - i + 1;
                        if span_len >= 3 {
                            if bracketed {
                                out_groups.push(format!("[{start_n}]{range_delim}[{prev_n}]"));
                            } else {
                                out_groups.push(format!("{start_n}{range_delim}{prev_n}"));
                            }
                            i = j + 1;
                            continue;
                        }
                    }
                    out_groups.push(entries[i].html.clone());
                    i += 1;
                }
                // Check if all entries were pure citation numbers (use group_delim or item_delim).
                let all_pure = entries.iter().all(|e| e.pure_cit_num.is_some());
                let sep = if all_pure {
                    self.citation
                        .cite_group_delimiter
                        .as_deref()
                        .unwrap_or(item_delim)
                } else {
                    after_delim
                };
                out_groups.join(sep)
            }
            CollapseMode::Year | CollapseMode::YearSuffix | CollapseMode::YearSuffixRanged => {
                let mut groups: Vec<(String, bool, Option<String>, Vec<String>)> = Vec::new();
                for entry in entries {
                    let can_merge = if let Some(ref cur_auth) = entry.author_group_key
                        && let Some(prev) = groups.last_mut()
                        && !prev.1
                        && prev.2.as_deref() == Some(cur_auth.as_str())
                    {
                        // Strip leading author + optional comma/space from entry.html
                        let stripped = strip_leading_author(&entry.html, cur_auth);
                        if !stripped.is_empty() {
                            prev.3.push(stripped);
                            prev.1 = entry.has_locator_or_suffix;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if !can_merge {
                        groups.push((
                            entry.html.clone(),
                            entry.has_locator_or_suffix,
                            entry.author_group_key.clone(),
                            Vec::new(),
                        ));
                    }
                }
                let mut rendered_groups: Vec<String> = Vec::with_capacity(groups.len());
                for (head, _, _, extra_tails) in groups {
                    if extra_tails.is_empty() {
                        rendered_groups.push(head);
                    } else {
                        let sep = self
                            .citation
                            .cite_group_delimiter
                            .as_deref()
                            .unwrap_or(", ");
                        let mut g = head;
                        for tail in extra_tails {
                            g.push_str(sep);
                            g.push_str(&tail);
                        }
                        rendered_groups.push(g);
                    }
                }
                let _ = (group_delim, range_delim);
                rendered_groups.join(after_delim)
            }
        }
    }
}

struct RenderedCitEntry {
    html: String,
    pure_cit_num: Option<(usize, bool)>,
    author_group_key: Option<String>,
    has_locator_or_suffix: bool,
}

fn strip_leading_author(full_html: &str, author: &str) -> String {
    let trimmed = full_html.trim_start();
    if let Some(after) = trimmed.strip_prefix(author) {
        after
            .trim_start_matches(|c: char| c == ',' || c.is_whitespace())
            .to_string()
    } else {
        String::new()
    }
}

// ---------------------------------------------------------------------------
// Comprehensive Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_article(
        key: &str,
        authors: Vec<(&str, &str)>,
        year: i32,
        title: &str,
        journal: &str,
        volume: &str,
        page: &str,
        lang: Option<&str>,
    ) -> Value {
        let auth_json: Vec<Value> = authors
            .into_iter()
            .map(|(f, g)| json!({ "family": f, "given": g }))
            .collect();
        let mut item_data = json!({
            "id": key,
            "type": "article-journal",
            "title": title,
            "author": auth_json,
            "container-title": journal,
            "volume": volume,
            "page": page,
            "issued": { "date-parts": [[year]] },
        });
        if let Some(l) = lang {
            item_data["language"] = json!(l);
        }
        json!({
            "id": key,
            "uris": [format!("http://zotero.org/users/1/items/{key}")],
            "itemData": item_data,
        })
    }

    fn key_fn(item: &Value) -> String {
        item.get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    }

    fn nature_like_csl() -> &'static str {
        r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US" page-range-format="minimal">
  <info>
    <title>Nature</title>
    <id>http://www.zotero.org/styles/nature</id>
    <category citation-format="numeric"/>
  </info>
  <macro name="author">
    <names variable="author">
      <name sort-separator=", " delimiter=", " and="symbol" initialize-with=". " delimiter-precedes-last="never" name-as-sort-order="all" et-al-min="6" et-al-use-first="1"/>
      <label form="short" prefix=" (" suffix=")"/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="issuance">
    <group delimiter=" ">
      <group delimiter=", ">
        <text variable="container-title" form="short" font-style="italic"/>
        <text variable="volume" font-weight="bold"/>
      </group>
      <text variable="page"/>
      <date variable="issued" prefix="(" suffix=")">
        <date-part name="year"/>
      </date>
    </group>
  </macro>
  <citation collapse="citation-number">
    <sort>
      <key variable="citation-number"/>
    </sort>
    <layout vertical-align="sup" delimiter=",">
      <text variable="citation-number"/>
    </layout>
  </citation>
  <bibliography et-al-min="6" et-al-use-first="1" second-field-align="flush">
    <layout suffix=".">
      <text variable="citation-number" suffix="."/>
      <group delimiter=". ">
        <text macro="author"/>
        <text variable="title"/>
        <text macro="issuance"/>
      </group>
    </layout>
  </bibliography>
</style>"#
    }

    fn gbt7714_numeric_csl() -> &'static str {
        r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="zh-CN">
  <info>
    <title>China National Standard GB/T 7714-2015 (numeric, 中文)</title>
    <id>http://www.zotero.org/styles/chinese-gb7714-2015-numeric</id>
    <category citation-format="numeric"/>
  </info>
  <locale xml:lang="en">
    <terms>
      <term name="et-al">et al.</term>
    </terms>
  </locale>
  <locale xml:lang="zh">
    <terms>
      <term name="et-al">等</term>
    </terms>
  </locale>
  <macro name="author">
    <names variable="author">
      <name initialize-with=" " name-as-sort-order="all" sort-separator=" " delimiter=", " et-al-min="4" et-al-use-first="3">
        <name-part name="family" text-case="uppercase"/>
      </name>
    </names>
  </macro>
  <macro name="type-code">
    <choose>
      <if type="article-journal">
        <text value="J" prefix="[" suffix="]"/>
      </if>
      <else-if type="book">
        <text value="M" prefix="[" suffix="]"/>
      </else-if>
      <else>
        <text value="Z" prefix="[" suffix="]"/>
      </else>
    </choose>
  </macro>
  <citation collapse="citation-number">
    <sort>
      <key variable="citation-number"/>
    </sort>
    <layout vertical-align="sup" prefix="[" suffix="]" delimiter=",">
      <text variable="citation-number"/>
    </layout>
  </citation>
  <bibliography second-field-align="flush">
    <layout locale="en" suffix=".">
      <text variable="citation-number" prefix="[" suffix="]"/>
      <text macro="author" suffix=". "/>
      <text variable="title"/>
      <text macro="type-code" suffix=". "/>
      <text variable="container-title" suffix=", "/>
      <date variable="issued" suffix=", ">
        <date-part name="year"/>
      </date>
      <text variable="volume"/>
      <text variable="page" prefix=": "/>
    </layout>
    <layout suffix=".">
      <text variable="citation-number" prefix="[" suffix="]"/>
      <text macro="author" suffix=". "/>
      <text variable="title"/>
      <text macro="type-code" suffix=". "/>
      <text variable="container-title" suffix=", "/>
      <date variable="issued" suffix=", ">
        <date-part name="year"/>
      </date>
      <text variable="volume"/>
      <text variable="page" prefix=": "/>
    </layout>
  </bibliography>
</style>"#
    }

    fn apa_like_author_date_csl() -> &'static str {
        r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>APA-like Author-Date</title>
    <id>http://www.zotero.org/styles/apa</id>
    <category citation-format="author-date"/>
  </info>
  <macro name="author-short">
    <names variable="author">
      <name form="short" and="symbol" delimiter=", " initialize-with=". "/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="author">
    <names variable="author">
      <name name-as-sort-order="all" and="symbol" sort-separator=", " initialize-with=". " delimiter=", " delimiter-precedes-last="always"/>
    </names>
  </macro>
  <macro name="issued">
    <group prefix="(" suffix=")">
      <date variable="issued">
        <date-part name="year"/>
      </date>
      <text variable="year-suffix"/>
    </group>
  </macro>
  <macro name="citation-locator">
    <group delimiter=" ">
      <label variable="locator" form="short"/>
      <text variable="locator"/>
    </group>
  </macro>
  <citation et-al-min="3" et-al-use-first="1" disambiguate-add-year-suffix="true" collapse="year">
    <sort>
      <key macro="author"/>
      <key variable="issued"/>
    </sort>
    <layout prefix="(" suffix=")" delimiter="; ">
      <group delimiter=", ">
        <text macro="author-short"/>
        <group>
          <date variable="issued">
            <date-part name="year"/>
          </date>
          <text variable="year-suffix"/>
        </group>
        <text macro="citation-locator"/>
      </group>
    </layout>
  </citation>
  <bibliography hanging-indent="true" et-al-min="21" et-al-use-first="19">
    <sort>
      <key macro="author"/>
      <key variable="issued"/>
      <key variable="title"/>
    </sort>
    <layout suffix=".">
      <text macro="author" suffix=" "/>
      <text macro="issued" suffix=". "/>
      <text variable="title" suffix=". "/>
      <group delimiter=", ">
        <text variable="container-title" font-style="italic"/>
        <text variable="volume" font-style="italic"/>
        <text variable="page"/>
      </group>
    </layout>
  </bibliography>
</style>"#
    }

    #[test]
    fn renders_nature_numeric_superscript_with_collapse_and_rich_bib() {
        let style = CompiledCslStyle::parse_xml_with_path(nature_like_csl(), None).unwrap();
        let a1 = make_article(
            "K1",
            vec![("Smith", "Alice"), ("Doe", "Bob")],
            2022,
            "Climate Dynamics",
            "Nature",
            "610",
            "100-108",
            None,
        );
        let a2 = make_article(
            "K2",
            vec![("Lee", "Chris")],
            2023,
            "Ocean Warming",
            "Science",
            "380",
            "210-219",
            None,
        );
        let a3 = make_article(
            "K3",
            vec![("Wang", "Dan")],
            2024,
            "Jet Shift",
            "Nat. Clim. Change",
            "14",
            "12-19",
            None,
        );

        let doc = style.render_document(
            &[
                CslCitationInput {
                    items: vec![a1.clone()],
                    note_index: 0,
                },
                CslCitationInput {
                    items: vec![a3, a1, a2],
                    note_index: 0,
                },
            ],
            key_fn,
        );
        assert!(doc.warnings.is_empty(), "{:?}", doc.warnings);
        assert_eq!(doc.unique_references, 3);
        assert_eq!(doc.citations[0].html, "1");
        assert!(doc.citations[0].superscript);
        // Sorted by citation-number [1, 2, 3] and collapsed with en-dash!
        assert_eq!(doc.citations[1].html, "1\u{2013}3");
        assert!(doc.citations[1].superscript);
        assert_eq!(doc.bibliography.len(), 3);
        assert_eq!(
            doc.bibliography[0],
            "1. Smith, A. & Doe, B. Climate Dynamics. <i>Nature</i>, <b>610</b> 100\u{2013}8 (2022)."
        );
    }

    #[test]
    fn renders_gbt7714_chinese_and_english_numeric() {
        let style = CompiledCslStyle::parse_xml_with_path(gbt7714_numeric_csl(), None).unwrap();
        let zh = make_article(
            "ZH1",
            vec![("张", "三"), ("李", "四"), ("王", "五"), ("赵", "六")],
            2024,
            "热带大气环流演变",
            "气象学报",
            "82",
            "1-15",
            Some("zh-CN"),
        );
        let en = make_article(
            "EN1",
            vec![
                ("Smith", "Alice"),
                ("Doe", "Bob"),
                ("Lee", "Chris"),
                ("Wang", "Dan"),
            ],
            2023,
            "Global Circulation Trends",
            "Journal of Climate",
            "36",
            "400-415",
            Some("en"),
        );

        let doc = style.render_document(
            &[
                CslCitationInput {
                    items: vec![zh],
                    note_index: 0,
                },
                CslCitationInput {
                    items: vec![en],
                    note_index: 0,
                },
            ],
            key_fn,
        );
        assert!(doc.warnings.is_empty(), "{:?}", doc.warnings);
        assert_eq!(doc.citations[0].html, "[1]");
        assert!(doc.citations[0].superscript);
        assert_eq!(doc.citations[1].html, "[2]");
        assert_eq!(
            doc.bibliography[0],
            "[1] 张三, 李四, 王五, 等. 热带大气环流演变[J]. 气象学报, 2024, 82: 1-15."
        );
        assert_eq!(
            doc.bibliography[1],
            "[2] SMITH A, DOE B, LEE C, et al. Global Circulation Trends[J]. Journal of Climate, 2023, 36: 400\u{2013}415."
        );
    }

    #[test]
    fn renders_apa_author_date_with_year_suffix_suppress_author_and_locator() {
        let style =
            CompiledCslStyle::parse_xml_with_path(apa_like_author_date_csl(), None).unwrap();
        let s1 = make_article(
            "S1",
            vec![("Smith", "Alice"), ("Doe", "Bob")],
            2024,
            "Alpha Paper",
            "Geophys. Res. Lett.",
            "51",
            "10-20",
            None,
        );
        let s2 = make_article(
            "S2",
            vec![("Smith", "Alice"), ("Doe", "Bob")],
            2024,
            "Beta Paper",
            "Geophys. Res. Lett.",
            "51",
            "21-30",
            None,
        );
        let mut s1_loc = s1.clone();
        s1_loc["locator"] = json!("42");
        s1_loc["label"] = json!("page");
        let mut s2_sup = s2.clone();
        s2_sup["suppress-author"] = json!(true);

        let doc = style.render_document(
            &[
                CslCitationInput {
                    items: vec![s2.clone(), s1.clone()],
                    note_index: 0,
                },
                CslCitationInput {
                    items: vec![s1_loc],
                    note_index: 0,
                },
                CslCitationInput {
                    items: vec![s2_sup],
                    note_index: 0,
                },
            ],
            key_fn,
        );
        assert!(doc.warnings.is_empty(), "{:?}", doc.warnings);
        assert!(!doc.citations[0].superscript);
        // Sorted Alpha then Beta -> 2024a, 2024b collapsed under Smith & Doe!
        assert_eq!(doc.citations[0].html, "(Smith & Doe, 2024a, 2024b)");
        assert_eq!(doc.citations[1].html, "(Smith & Doe, 2024a, p. 42)");
        assert_eq!(doc.citations[2].html, "(2024b)");
        assert!(doc.bibliography[0].contains(
            "(2024a). Alpha Paper. <i>Geophys. Res. Lett.</i>, <i>51</i>, 10\u{2013}20."
        ));
        assert!(doc.bibliography[1].contains("(2024b). Beta Paper."));
    }

    #[test]
    fn loads_dependent_style_from_styles_dir() {
        let dir = crate::TempDirGuard::create_unique("csl_dep");
        let parent_path = dir.path().join("nature.csl");
        let child_path = dir.path().join("nature-climate-change.csl");
        fs::write(&parent_path, nature_like_csl()).unwrap();
        fs::write(
            &child_path,
            r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" version="1.0" default-locale="en-GB">
  <info>
    <title>Nature Climate Change</title>
    <id>http://www.zotero.org/styles/nature-climate-change</id>
    <link rel="independent-parent" href="http://www.zotero.org/styles/nature"/>
    <category citation-format="numeric"/>
  </info>
</style>"#,
        )
        .unwrap();

        let compiled = CompiledCslStyle::from_file(&child_path, Some(dir.path())).unwrap();
        assert_eq!(compiled.title, "Nature Climate Change");
        assert_eq!(compiled.default_locale.as_deref(), Some("en-GB"));
        assert!(!compiled.is_stub());
        let a1 = make_article(
            "K1",
            vec![("Frierson", "Dargan")],
            2013,
            "Hemispheric Asymmetry",
            "Nat. Geosci.",
            "6",
            "940-944",
            None,
        );
        let doc = compiled.render_document(
            &[CslCitationInput {
                items: vec![a1],
                note_index: 0,
            }],
            key_fn,
        );
        assert_eq!(doc.citations[0].html, "1");
        assert!(doc.citations[0].superscript);
    }

    #[test]
    fn group_suppresses_all_content_when_all_invoked_variables_are_empty() {
        let csl = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info><title>Group Test</title><id>http://www.zotero.org/styles/group-test</id></info>
  <citation><layout><text value="ok"/></layout></citation>
  <bibliography>
    <layout suffix=".">
      <text variable="title"/>
      <group prefix=" [" suffix="]">
        <text term="retrieved" suffix=" "/>
        <text variable="URL"/>
      </group>
    </layout>
  </bibliography>
</style>"#;
        let style = CompiledCslStyle::parse_xml_with_path(csl, None).unwrap();
        let a1 = make_article(
            "K1",
            vec![("Smith", "A")],
            2020,
            "Paper",
            "J",
            "1",
            "1-2",
            None,
        );
        let doc = style.render_document(
            &[CslCitationInput {
                items: vec![a1],
                note_index: 0,
            }],
            key_fn,
        );
        assert_eq!(doc.bibliography[0], "Paper.");
    }

    #[test]
    fn sort_key_honors_names_min_before_names_use_first() {
        let macro_sort_csl = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info><title>Sort Names Min</title><id>http://www.zotero.org/styles/sort-names-min</id></info>
  <macro name="author">
    <names variable="author">
      <name name-as-sort-order="all" sort-separator=", " delimiter=", " initialize-with=". "/>
    </names>
  </macro>
  <citation><layout><text variable="title"/></layout></citation>
  <bibliography>
    <sort>
      <key macro="author" names-min="3" names-use-first="1"/>
      <key variable="title"/>
    </sort>
    <layout suffix=".">
      <text variable="title"/>
    </layout>
  </bibliography>
</style>"#;

        let style = CompiledCslStyle::parse_xml_with_path(macro_sort_csl, None).unwrap();
        // Two 2-author papers (< names-min 3) must NOT truncate to 1 author, so second author
        // decides order (Beta < Zebra) even when Zebra has an earlier title ("A-Zebra" < "Z-Beta").
        // Two 3-author papers (>= names-min 3) DO truncate to 1 author ("Smith et al.", which sorts
        // before "Smith, ..."), so they tie-break on title ("Alpha" < "Omega") despite Adams < Yarrow.
        let two_auth_z = make_article(
            "K1",
            vec![("Smith", "Alice"), ("Zebra", "Carl")],
            2020,
            "A-Zebra Paper",
            "J",
            "1",
            "1",
            None,
        );
        let two_auth_b = make_article(
            "K2",
            vec![("Smith", "Alice"), ("Beta", "Bob")],
            2020,
            "Z-Beta Paper",
            "J",
            "1",
            "2",
            None,
        );
        let three_auth_omega = make_article(
            "K3",
            vec![("Smith", "Alice"), ("Adams", "Dan"), ("Lee", "Eva")],
            2020,
            "Omega Paper",
            "J",
            "1",
            "3",
            None,
        );
        let three_auth_alpha = make_article(
            "K4",
            vec![("Smith", "Alice"), ("Yarrow", "Fay"), ("Kim", "Gia")],
            2020,
            "Alpha Paper",
            "J",
            "1",
            "4",
            None,
        );

        let doc = style.render_document(
            &[CslCitationInput {
                items: vec![
                    two_auth_z.clone(),
                    three_auth_omega.clone(),
                    two_auth_b.clone(),
                    three_auth_alpha.clone(),
                ],
                note_index: 0,
            }],
            key_fn,
        );
        assert_eq!(
            doc.bibliography,
            vec![
                "Alpha Paper.",
                "Omega Paper.",
                "Z-Beta Paper.",
                "A-Zebra Paper.",
            ]
        );

        let var_sort_csl = macro_sort_csl.replace(
            r#"<key macro="author" names-min="3" names-use-first="1"/>"#,
            r#"<key variable="author" names-min="3" names-use-first="1"/>"#,
        );
        let var_style = CompiledCslStyle::parse_xml_with_path(&var_sort_csl, None).unwrap();
        let var_doc = var_style.render_document(
            &[CslCitationInput {
                items: vec![two_auth_z, three_auth_omega, two_auth_b, three_auth_alpha],
                note_index: 0,
            }],
            key_fn,
        );
        assert_eq!(
            var_doc.bibliography,
            vec![
                "Alpha Paper.",
                "Omega Paper.",
                "Z-Beta Paper.",
                "A-Zebra Paper.",
            ]
        );
    }

    #[test]
    fn disambiguation_honors_et_al_min_declared_on_name_element() {
        let csl_min3 = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info><title>Name Et-Al Disambig</title><id>http://www.zotero.org/styles/name-et-al-disambig</id></info>
  <macro name="author-short">
    <names variable="author">
      <name form="short" and="symbol" delimiter=", " et-al-min="3" et-al-use-first="1"/>
    </names>
  </macro>
  <citation disambiguate-add-names="true">
    <layout prefix="(" suffix=")" delimiter="; ">
      <group delimiter=", ">
        <text macro="author-short"/>
        <date variable="issued"><date-part name="year"/></date>
      </group>
    </layout>
  </citation>
</style>"#;

        let style = CompiledCslStyle::parse_xml_with_path(csl_min3, None).unwrap();
        let a1 = make_article(
            "A1",
            vec![("Smith", "Alice"), ("Doe", "Bob"), ("Jones", "Carol")],
            2024,
            "First",
            "J",
            "1",
            "1",
            None,
        );
        let a2 = make_article(
            "A2",
            vec![("Smith", "Alice"), ("Doe", "Bob"), ("Brown", "Dan")],
            2024,
            "Second",
            "J",
            "1",
            "2",
            None,
        );
        let doc = style.render_document(
            &[CslCitationInput {
                items: vec![a1, a2],
                note_index: 0,
            }],
            key_fn,
        );
        assert_eq!(
            doc.citations[0].html,
            "(Smith, Doe, & Jones, 2024; Smith, Doe, & Brown, 2024)"
        );

        let csl_min4_first2 = csl_min3.replace(
            r#"et-al-min="3" et-al-use-first="1""#,
            r#"et-al-min="4" et-al-use-first="2""#,
        );
        let style4 = CompiledCslStyle::parse_xml_with_path(&csl_min4_first2, None).unwrap();
        let b1 = make_article(
            "B1",
            vec![
                ("Smith", "Alice"),
                ("Doe", "Bob"),
                ("Jones", "Carol"),
                ("Alpha", "Eve"),
            ],
            2024,
            "Third",
            "J",
            "1",
            "3",
            None,
        );
        let b2 = make_article(
            "B2",
            vec![
                ("Smith", "Alice"),
                ("Doe", "Bob"),
                ("Brown", "Dan"),
                ("Beta", "Fay"),
            ],
            2024,
            "Fourth",
            "J",
            "1",
            "4",
            None,
        );
        let doc4 = style4.render_document(
            &[CslCitationInput {
                items: vec![b1, b2],
                note_index: 0,
            }],
            key_fn,
        );
        assert_eq!(
            doc4.citations[0].html,
            "(Smith, Doe, Jones, et al., 2024; Smith, Doe, Brown, et al., 2024)"
        );
    }

    #[test]
    fn missing_issued_dates_sort_after_dated_items_in_both_orders() {
        let make_undated = |key: &str, title: &str| {
            json!({
                "id": key,
                "uris": [format!("http://zotero.org/users/1/items/{key}")],
                "itemData": {
                    "id": key,
                    "type": "article-journal",
                    "title": title,
                    "author": [{"family": "Smith", "given": "Alice"}],
                }
            })
        };
        let desc_csl = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info><title>Date Sort</title><id>http://www.zotero.org/styles/date-sort</id></info>
  <citation><layout><text variable="title"/></layout></citation>
  <bibliography>
    <sort>
      <key variable="issued" sort="descending"/>
      <key variable="title"/>
    </sort>
    <layout suffix=".">
      <text variable="title"/>
    </layout>
  </bibliography>
</style>"#;

        let item_2020 = make_article(
            "D1",
            vec![("Smith", "Alice")],
            2020,
            "Year 2020",
            "J",
            "1",
            "1",
            None,
        );
        let item_2024 = make_article(
            "D2",
            vec![("Smith", "Alice")],
            2024,
            "Year 2024",
            "J",
            "1",
            "2",
            None,
        );
        let item_bce = make_article(
            "D3",
            vec![("Smith", "Alice")],
            -500,
            "Year BCE",
            "J",
            "1",
            "3",
            None,
        );
        let item_nd = make_undated("D4", "Undated");

        let desc_style = CompiledCslStyle::parse_xml_with_path(desc_csl, None).unwrap();
        let desc_doc = desc_style.render_document(
            &[CslCitationInput {
                items: vec![
                    item_nd.clone(),
                    item_2020.clone(),
                    item_bce.clone(),
                    item_2024.clone(),
                ],
                note_index: 0,
            }],
            key_fn,
        );
        assert_eq!(
            desc_doc.bibliography,
            vec!["Year 2024.", "Year 2020.", "Year BCE.", "Undated."]
        );

        let asc_csl = desc_csl.replace(r#"sort="descending""#, r#"sort="ascending""#);
        let asc_style = CompiledCslStyle::parse_xml_with_path(&asc_csl, None).unwrap();
        let asc_doc = asc_style.render_document(
            &[CslCitationInput {
                items: vec![item_nd, item_2024, item_2020, item_bce],
                note_index: 0,
            }],
            key_fn,
        );
        assert_eq!(
            asc_doc.bibliography,
            vec!["Year BCE.", "Year 2020.", "Year 2024.", "Undated."]
        );
    }

    #[test]
    fn dependent_parent_rejects_backslash_traversal_and_blocks_ambient_fallback_in_sandbox() {
        let dir = crate::TempDirGuard::create_unique("csl_dep_sandbox");
        let sandbox_dir = dir.path().join("sandbox");
        let ambient_dir = dir.path().join("ambient");
        fs::create_dir_all(&sandbox_dir).unwrap();
        fs::create_dir_all(&ambient_dir).unwrap();

        fs::write(ambient_dir.join("nature.csl"), nature_like_csl()).unwrap();
        fs::write(dir.path().join("secret.csl"), nature_like_csl()).unwrap();

        // 1. Backslash traversal `..\..\secret` and forward `../secret` in parent href MUST be rejected
        for evil_href in [
            r"http://example.org/..\..\secret",
            r"..\..\secret",
            "http://example.org/foo/../secret",
            "http://example.org/..",
            "http://example.org/.hidden",
        ] {
            let child_path = sandbox_dir.join("evil-dep.csl");
            fs::write(
                &child_path,
                format!(
                    r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" version="1.0">
  <info>
    <title>Evil Dep</title>
    <id>http://www.zotero.org/styles/evil-dep</id>
    <link rel="independent-parent" href="{evil_href}"/>
  </info>
</style>"#
                ),
            )
            .unwrap();
            let err = CompiledCslStyle::from_file_sandboxed(&child_path, Some(&sandbox_dir))
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("unsafe"),
                "expected unsafe parent error for '{evil_href}', got: {err}"
            );
            assert_eq!(
                slug_from_uri_or_path(r"http://example.org/..\..\secret", None),
                "secret"
            );
        }

        // 2. Sandboxed lookup does NOT fall back to ambient Zotero dir even when styles_dir is None
        let dep_nature = sandbox_dir.join("dep-nature.csl");
        fs::write(
            &dep_nature,
            r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" version="1.0">
  <info>
    <title>Dep Nature</title>
    <id>http://www.zotero.org/styles/dep-nature</id>
    <link rel="independent-parent" href="http://www.zotero.org/styles/nature"/>
  </info>
</style>"#,
        )
        .unwrap();

        let non_sandboxed = find_parent_csl_file_with_ambient(
            "http://www.zotero.org/styles/nature",
            None,
            Some(&sandbox_dir),
            true,
            Some(&ambient_dir),
        )
        .unwrap();
        assert_eq!(non_sandboxed.is_some(), true);

        let sandboxed_no_dir = find_parent_csl_file_with_ambient(
            "http://www.zotero.org/styles/nature",
            None,
            Some(&sandbox_dir),
            false,
            Some(&ambient_dir),
        )
        .unwrap();
        assert!(sandboxed_no_dir.is_none());

        let sandboxed_with_dir = find_parent_csl_file_with_ambient(
            "http://www.zotero.org/styles/nature",
            Some(&sandbox_dir),
            Some(&sandbox_dir),
            false,
            Some(&ambient_dir),
        )
        .unwrap();
        assert!(sandboxed_with_dir.is_none());

        // 3. Symlink parent pointing outside styles_dir MUST be rejected
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                ambient_dir.join("nature.csl"),
                sandbox_dir.join("nature.csl"),
            )
            .unwrap();
            let err = CompiledCslStyle::from_file_sandboxed(&dep_nature, Some(&sandbox_dir))
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("outside styles directory"),
                "expected symlink escape error, got: {err}"
            );
        }
    }

    #[test]
    fn precomputed_sort_keys_preserve_csl_order_and_scale_linearly() {
        let make_custom = |key: &str,
                           authors: Option<Vec<(&str, &str)>>,
                           year: Option<i64>,
                           title: Option<&str>,
                           locator: Option<&str>,
                           prefix: Option<&str>,
                           suffix: Option<&str>,
                           suppress_author: bool| {
            let mut item_data = serde_json::Map::new();
            item_data.insert("id".to_string(), json!(key));
            item_data.insert("type".to_string(), json!("article-journal"));
            if let Some(t) = title {
                item_data.insert("title".to_string(), json!(t));
            }
            if let Some(auths) = authors {
                let arr: Vec<Value> = auths
                    .into_iter()
                    .map(|(f, g)| json!({"family": f, "given": g}))
                    .collect();
                item_data.insert("author".to_string(), Value::Array(arr));
            }
            if let Some(y) = year {
                item_data.insert("issued".to_string(), json!({"date-parts": [[y]]}));
            }
            let mut root = serde_json::Map::new();
            root.insert("id".to_string(), json!(key));
            root.insert(
                "uris".to_string(),
                json!([format!("http://zotero.org/users/1/items/{key}")]),
            );
            if let Some(loc) = locator {
                root.insert("locator".to_string(), json!(loc));
            }
            if let Some(pfx) = prefix {
                root.insert("prefix".to_string(), json!(pfx));
            }
            if let Some(sfx) = suffix {
                root.insert("suffix".to_string(), json!(sfx));
            }
            if suppress_author {
                root.insert("suppress-author".to_string(), json!(true));
            }
            root.insert("itemData".to_string(), Value::Object(item_data));
            Value::Object(root)
        };

        // 1. Verify ascending and descending sort across macro, name, date, and missing values,
        //    plus preservation of citation-specific locator/prefix/suffix/suppress-author.
        let asc_csl = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info><title>Precomputed Sort Semantics</title><id>http://www.zotero.org/styles/precomputed-sort-semantics</id></info>
  <macro name="author-sort">
    <names variable="author">
      <name name-as-sort-order="all" sort-separator=", " delimiter=", "/>
    </names>
  </macro>
  <macro name="author-short">
    <names variable="author">
      <name form="short" delimiter=", "/>
    </names>
  </macro>
  <citation>
    <sort>
      <key variable="author"/>
      <key variable="issued" sort="ascending"/>
      <key variable="title"/>
    </sort>
    <layout prefix="(" suffix=")" delimiter="; ">
      <group delimiter=", ">
        <text macro="author-short"/>
        <date variable="issued"><date-part name="year"/></date>
        <text variable="locator"/>
      </group>
    </layout>
  </citation>
  <bibliography>
    <sort>
      <key macro="author-sort" sort="ascending"/>
      <key variable="issued" sort="ascending"/>
      <key variable="title" sort="ascending"/>
    </sort>
    <layout suffix=".">
      <text variable="title"/>
    </layout>
  </bibliography>
</style>"#;

        let desc_csl = asc_csl
            .replace(
                r#"<key macro="author-sort" sort="ascending"/>"#,
                r#"<key macro="author-sort" sort="descending"/>"#,
            )
            .replace(
                r#"<key variable="issued" sort="ascending"/>"#,
                r#"<key variable="issued" sort="descending"/>"#,
            )
            .replace(
                r#"<key variable="title" sort="ascending"/>"#,
                r#"<key variable="title" sort="descending"/>"#,
            );

        let alpha_2022 = make_custom(
            "K1",
            Some(vec![("Alpha", "Ann")]),
            Some(2022),
            Some("Alpha 2022"),
            Some("p. 5"),
            Some("cf."),
            None,
            false,
        );
        let alpha_2019 = make_custom(
            "K2",
            Some(vec![("Alpha", "Ann")]),
            Some(2019),
            Some("Alpha 2019"),
            None,
            None,
            Some("for details"),
            true,
        );
        let alpha_nd = make_custom(
            "K3",
            Some(vec![("Alpha", "Ann")]),
            None,
            Some("Alpha Undated"),
            None,
            None,
            None,
            false,
        );
        let beta_2020 = make_custom(
            "K4",
            Some(vec![("Beta", "Bob")]),
            Some(2020),
            Some("Beta 2020"),
            Some("p. 12"),
            None,
            None,
            false,
        );
        let no_author = make_custom(
            "K5",
            None,
            Some(2021),
            Some("No Author 2021"),
            None,
            None,
            None,
            false,
        );

        let inputs = vec![CslCitationInput {
            items: vec![
                no_author.clone(),
                beta_2020.clone(),
                alpha_nd.clone(),
                alpha_2022.clone(),
                alpha_2019.clone(),
            ],
            note_index: 0,
        }];

        let asc_style = CompiledCslStyle::parse_xml_with_path(asc_csl, None).unwrap();
        let asc_doc = asc_style.render_document(&inputs, key_fn);
        // Ascending: Alpha (2019 < 2022 < undated), then Beta (2020), then missing author last.
        assert_eq!(
            asc_doc.bibliography,
            vec![
                "Alpha 2019.",
                "Alpha 2022.",
                "Alpha Undated.",
                "Beta 2020.",
                "No Author 2021.",
            ]
        );
        // Citation preserves suppress-author, suffix, prefix, and locator after sorting.
        assert_eq!(
            asc_doc.citations[0].html,
            "(2019 for details; cf. Alpha, 2022, p. 5; Alpha; Beta, 2020, p. 12; 2021)"
        );

        let desc_style = CompiledCslStyle::parse_xml_with_path(&desc_csl, None).unwrap();
        let desc_doc = desc_style.render_document(&inputs, key_fn);
        // Descending: Beta (2020) before Alpha (2022 > 2019 > undated), and missing author still last.
        assert_eq!(
            desc_doc.bibliography,
            vec![
                "Beta 2020.",
                "Alpha 2022.",
                "Alpha 2019.",
                "Alpha Undated.",
                "No Author 2021.",
            ]
        );

        // 2. Verify exact linear O(N) / O(M) sort-key evaluation scaling (not O(N log N)).
        let bib_only_csl = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info><title>Linear Scaling</title><id>http://www.zotero.org/styles/linear-scaling</id></info>
  <macro name="author-sort">
    <names variable="author">
      <name name-as-sort-order="all" sort-separator=", " delimiter=", "/>
    </names>
  </macro>
  <citation>
    <sort>
      <key variable="author"/>
      <key variable="issued"/>
    </sort>
    <layout prefix="(" suffix=")" delimiter="; "><text variable="title"/></layout>
  </citation>
  <bibliography>
    <sort>
      <key macro="author-sort"/>
      <key variable="issued"/>
      <key variable="title"/>
    </sort>
    <layout suffix="."><text variable="title"/></layout>
  </bibliography>
</style>"#;
        let scale_style = CompiledCslStyle::parse_xml_with_path(bib_only_csl, None).unwrap();

        let make_batch = |n: usize| -> Vec<Value> {
            (0..n)
                .map(|i| {
                    let rev = n - i;
                    make_article(
                        &format!("LIN{i:03}"),
                        vec![(&format!("Author{rev:03}"), "Ada")],
                        2000 + (i % 20) as i32,
                        &format!("Title {rev:03}"),
                        "Journal",
                        "1",
                        "1-5",
                        None,
                    )
                })
                .collect()
        };

        // Single-item citations skip citation sort, so only bibliography sort evaluates 3 keys * N items.
        let batch_10: Vec<CslCitationInput> = make_batch(10)
            .into_iter()
            .enumerate()
            .map(|(i, item)| CslCitationInput {
                items: vec![item],
                note_index: i as u64,
            })
            .collect();
        SORT_KEY_EVAL_COUNT.with(|c| c.set(0));
        let _ = scale_style.render_document(&batch_10, key_fn);
        let evals_10 = SORT_KEY_EVAL_COUNT.with(|c| c.get());
        assert_eq!(evals_10, 10 * 3);

        let batch_40: Vec<CslCitationInput> = make_batch(40)
            .into_iter()
            .enumerate()
            .map(|(i, item)| CslCitationInput {
                items: vec![item],
                note_index: i as u64,
            })
            .collect();
        SORT_KEY_EVAL_COUNT.with(|c| c.set(0));
        let _ = scale_style.render_document(&batch_40, key_fn);
        let evals_40 = SORT_KEY_EVAL_COUNT.with(|c| c.get());
        assert_eq!(evals_40, 40 * 3);
        assert_eq!(evals_40, evals_10 * 4);

        // Multi-citation cluster of 12 items: 12 * 3 bib keys + 12 * 2 citation keys = 60.
        let cluster_12 = vec![CslCitationInput {
            items: make_batch(12),
            note_index: 0,
        }];
        SORT_KEY_EVAL_COUNT.with(|c| c.set(0));
        let _ = scale_style.render_document(&cluster_12, key_fn);
        let evals_cluster_12 = SORT_KEY_EVAL_COUNT.with(|c| c.get());
        assert_eq!(evals_cluster_12, 12 * 3 + 12 * 2);
    }

    #[test]
    fn multibyte_utf8_characters_preserve_nocase_and_inline_html_tags() {
        let make_style = |case_attr: &str| {
            let xml = format!(
                r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0">
  <info><title>Test</title><id>http://example.org/test</id></info>
  <citation><layout><text variable="citation-number"/></layout></citation>
  <bibliography><layout><text variable="title" text-case="{case_attr}"/></layout></bibliography>
</style>"#
            );
            CompiledCslStyle::parse_xml_with_path(&xml, None).unwrap()
        };

        let render_title = |style: &CompiledCslStyle, title: &str| -> String {
            let cites = vec![CslCitationInput {
                items: vec![json!({
                    "id": "k1",
                    "type": "article-journal",
                    "title": title,
                })],
                note_index: 0,
            }];
            style
                .render_document(&cites, |v| v["id"].as_str().unwrap().to_string())
                .bibliography
                .into_iter()
                .next()
                .unwrap()
        };

        let title_style = make_style("title");
        let sentence_style = make_style("sentence");
        let lower_style = make_style("lowercase");
        let upper_style = make_style("uppercase");

        let title_accent = "Évolution of <span class=\"nocase\">DNA</span> in <i>Drosophila</i>";
        let out_title = render_title(&title_style, title_accent);
        assert!(
            out_title.contains("<span class=\"nocase\">DNA</span>"),
            "{out_title}"
        );
        assert!(out_title.contains("<i>Drosophila</i>"), "{out_title}");
        assert!(!out_title.contains("<Span"), "{out_title}");

        let title_en_dash =
            "Übersicht of <i>Alpha</i>–beta <span class=\"nocase\">mRNA</span> and α-helix";
        let out_sentence = render_title(&sentence_style, title_en_dash);
        assert!(out_sentence.contains("<i>alpha</i>"), "{out_sentence}");
        assert!(
            out_sentence.contains("<span class=\"nocase\">mRNA</span>"),
            "{out_sentence}"
        );
        assert!(!out_sentence.contains("<Span"), "{out_sentence}");

        let title_greek_cjk =
            "α-Tocopherol 研究 of <span class=\"nocase\">CRISPR</span> in <i>Mus</i>";
        let out_lower = render_title(&lower_style, title_greek_cjk);
        assert!(
            out_lower.contains("<span class=\"nocase\">CRISPR</span>"),
            "{out_lower}"
        );
        assert!(out_lower.contains("<i>mus</i>"), "{out_lower}");

        let out_upper = render_title(
            &upper_style,
            "–Prefix <span class=\"nocase\">pH</span> and <i>in vivo</i>",
        );
        assert!(
            out_upper.contains("<span class=\"nocase\">pH</span>"),
            "{out_upper}"
        );
        assert!(out_upper.contains("<i>IN VIVO</i>"), "{out_upper}");
    }
}
